//! The video view: paints the frames a media session presents through
//! GPUI's sprite atlas (PLAN §5.4, §6.5).
//!
//! The CPU BGRA path copies each presented slot into one immutable
//! [`RenderImage`], paints it, and drops the previous image so the atlas does
//! not grow. That copy and GPUI's own upload (two more copies on the wgpu
//! renderer, per spike B) are what the media gate pays for presentation, so
//! the view times them.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{
    Bounds, Context, Corners, IntoElement, ParentElement as _, Pixels, Render, RenderImage,
    Styled as _, Window, canvas, div, point, px, rgb, size,
};
use lt_format_api::stream::pattern;
use lt_format_host::stream::{FrameLease, MediaSession};

/// A decoded picture the view may read until it drops it.
pub trait Picture {
    /// Presentation time.
    fn pts_us(&self) -> i64;
    /// The generation that produced it.
    fn generation(&self) -> u32;
    /// Width in pixels.
    fn width(&self) -> u32;
    /// Height in pixels.
    fn height(&self) -> u32;
    /// Bytes between rows.
    fn stride(&self) -> usize;
    /// BGRA8 rows, `stride()` bytes apart.
    fn pixels(&self) -> &[u8];
}

impl Picture for FrameLease {
    fn pts_us(&self) -> i64 {
        Self::pts_us(self)
    }

    fn generation(&self) -> u32 {
        Self::generation(self)
    }

    fn width(&self) -> u32 {
        Self::width(self)
    }

    fn height(&self) -> u32 {
        Self::height(self)
    }

    fn stride(&self) -> usize {
        Self::stride(self)
    }

    fn pixels(&self) -> &[u8] {
        Self::pixels(self)
    }
}

/// Where a view gets its pictures.
pub trait FrameFeed: 'static {
    /// What it hands out.
    type Picture: Picture;

    /// The picture to show now, if a new one is due.
    fn next_picture(&self) -> Option<Self::Picture>;

    /// The subtitle cue covering the clock.
    fn subtitle(&self) -> Option<String>;

    /// The media clock.
    fn clock_us(&self) -> i64;
}

impl FrameFeed for Arc<MediaSession> {
    type Picture = FrameLease;

    fn next_picture(&self) -> Option<FrameLease> {
        self.next_frame()
    }

    fn subtitle(&self) -> Option<String> {
        MediaSession::subtitle(self)
    }

    fn clock_us(&self) -> i64 {
        MediaSession::clock_us(self)
    }
}

/// One picture the view handed to GPUI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    /// `CLOCK_MONOTONIC` nanoseconds when the view decided to show it.
    pub decided_ns: u64,
    /// `CLOCK_MONOTONIC` nanoseconds when GPUI first painted it, 0 until then.
    pub painted_ns: u64,
    /// The picture's presentation time.
    pub pts_us: i64,
    /// The media clock when it was chosen; `clock_us - pts_us` is its lateness.
    pub clock_us: i64,
    /// Its generation.
    pub generation: u32,
    /// The conformance counter in its pixels, when it has one.
    pub counter: Option<u32>,
    /// Whether it is a flash frame.
    pub flash: bool,
    /// Copying the slot into a `RenderImage`.
    pub copy: Duration,
    /// The `paint_image` call.
    pub paint: Duration,
    /// Bytes copied.
    pub bytes: u64,
}

/// What the view records, drained by a recorder.
#[derive(Debug, Default)]
pub struct VideoLog {
    /// Pictures shown since the last drain.
    pub shown: Vec<Shown>,
    /// Frames the view rendered, with or without a new picture.
    pub renders: u64,
}

impl VideoLog {
    fn painted(&mut self, painted_ns: u64, paint: Duration) {
        if let Some(last) = self.shown.last_mut()
            && last.painted_ns == 0
        {
            last.painted_ns = painted_ns;
            last.paint = paint;
        }
    }
}

/// `CLOCK_MONOTONIC` in nanoseconds: the clock every process of a
/// measurement shares, unlike `Instant`, which has no absolute value.
#[must_use]
pub fn monotonic_ns() -> u64 {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    u64::try_from(now.tv_sec).unwrap_or(0) * 1_000_000_000 + u64::try_from(now.tv_nsec).unwrap_or(0)
}

/// Copies a picture into an immutable GPUI image, packing rows tightly.
///
/// # Panics
///
/// When the picture's pixels are shorter than its size says.
#[must_use]
pub fn render_image(picture: &impl Picture) -> RenderImage {
    let (width, height) = (picture.width(), picture.height());
    let row = width as usize * 4;
    let stride = picture.stride();
    let pixels = picture.pixels();
    let mut bytes = Vec::with_capacity(row * height as usize);
    if stride == row {
        bytes.extend_from_slice(&pixels[..row * height as usize]);
    } else {
        for y in 0..height as usize {
            bytes.extend_from_slice(&pixels[y * stride..y * stride + row]);
        }
    }
    let buffer = image::RgbaImage::from_raw(width, height, bytes)
        .expect("tightly packed rows match the picture's size");
    RenderImage::new([image::Frame::new(buffer)])
}

/// The largest centred box of the picture's aspect inside `bounds`.
#[must_use]
pub fn fit(bounds: Bounds<Pixels>, width: u32, height: u32) -> Bounds<Pixels> {
    let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if width == 0 || height == 0 || bw <= 0.0 || bh <= 0.0 {
        return Bounds::new(bounds.origin, size(px(0.0), px(0.0)));
    }
    #[allow(clippy::cast_precision_loss)] // Pictures are far below 2^24 pixels across.
    let aspect = width as f32 / height as f32;
    let (w, h) = if bw / bh > aspect {
        (bh * aspect, bh)
    } else {
        (bw, bw / aspect)
    };
    Bounds::new(
        point(
            bounds.origin.x + px((bw - w) / 2.0),
            bounds.origin.y + px((bh - h) / 2.0),
        ),
        size(px(w), px(h)),
    )
}

/// Frames missing between consecutive pictures of one generation: the gaps
/// in the conformance counter. A seek, a new generation or a picture
/// without a counter starts a new run.
#[must_use]
pub fn missing_between(shown: &[Shown]) -> u64 {
    let mut missing = 0;
    let mut previous: Option<(u32, u32)> = None;
    for picture in shown {
        let Some(counter) = picture.counter else {
            previous = None;
            continue;
        };
        if let Some((generation, last)) = previous
            && generation == picture.generation
            && counter > last
        {
            missing += u64::from(counter - last - 1);
        }
        previous = Some((picture.generation, counter));
    }
    missing
}

/// The conformance counter and flash of a picture's pixels.
fn read_pattern(picture: &impl Picture) -> (Option<u32>, bool) {
    let (stride, w, h) = (picture.stride(), picture.width(), picture.height());
    (
        pattern::frame_index(picture.pixels(), stride, w, h),
        pattern::is_flash(picture.pixels(), stride, w, h),
    )
}

/// A view that shows what its feed presents.
pub struct VideoView<F: FrameFeed> {
    feed: F,
    shown: Option<(Arc<RenderImage>, u32, u32)>,
    /// Images replaced last frame, dropped from the atlas this frame.
    retired: Vec<Arc<RenderImage>>,
    fresh: bool,
    cue: Option<String>,
    log: Rc<RefCell<VideoLog>>,
}

impl<F: FrameFeed> VideoView<F> {
    /// A view over `feed` that records into `log`.
    pub fn new(feed: F, log: Rc<RefCell<VideoLog>>) -> Self {
        Self {
            feed,
            shown: None,
            retired: Vec::new(),
            fresh: false,
            cue: None,
            log,
        }
    }

    /// Takes the picture that is due, if any, and retires the one it replaces.
    fn advance(&mut self, window: &mut Window) {
        for image in self.retired.drain(..) {
            window
                .drop_image(image)
                .expect("dropping an atlas image cannot fail");
        }
        self.fresh = false;
        let mut log = self.log.borrow_mut();
        log.renders += 1;
        self.cue = self.feed.subtitle();
        let decided_ns = monotonic_ns();
        let clock_us = self.feed.clock_us();
        let Some(picture) = self.feed.next_picture() else {
            return;
        };
        let started = Instant::now();
        let image = Arc::new(render_image(&picture));
        let copy = started.elapsed();
        let (counter, flash) = read_pattern(&picture);
        log.shown.push(Shown {
            decided_ns,
            painted_ns: 0,
            pts_us: picture.pts_us(),
            clock_us,
            generation: picture.generation(),
            counter,
            flash,
            copy,
            paint: Duration::ZERO,
            bytes: (picture.width() * picture.height() * 4).into(),
        });
        let (width, height) = (picture.width(), picture.height());
        drop(picture);
        if let Some((old, ..)) = self.shown.replace((image, width, height)) {
            self.retired.push(old);
        }
        self.fresh = true;
    }
}

impl<F: FrameFeed> Render for VideoView<F> {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        window.request_animation_frame();
        self.advance(window);
        let shown = self.shown.clone();
        let fresh = self.fresh;
        let log = Rc::clone(&self.log);
        let canvas = canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let Some((image, width, height)) = shown else {
                    return;
                };
                let dest = fit(bounds, width, height);
                let painted_ns = monotonic_ns();
                let started = Instant::now();
                window
                    .paint_image(dest, dest, Corners::default(), image, 0, false)
                    .expect("frame 0 of a video image exists");
                if fresh {
                    log.borrow_mut().painted(painted_ns, started.elapsed());
                }
            },
        )
        .size_full();
        let mut view = div().size_full().bg(rgb(0x00_00_00)).child(canvas);
        if let Some(cue) = &self.cue {
            view = view.child(
                div()
                    .absolute()
                    .bottom(px(32.0))
                    .w_full()
                    .flex()
                    .justify_center()
                    .text_color(rgb(0xff_ff_ff))
                    .child(cue.clone()),
            );
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(counter: Option<u32>, generation: u32) -> Shown {
        Shown {
            decided_ns: 0,
            painted_ns: 0,
            pts_us: 0,
            clock_us: 0,
            generation,
            counter,
            flash: false,
            copy: Duration::ZERO,
            paint: Duration::ZERO,
            bytes: 0,
        }
    }

    #[test]
    fn gaps_in_the_counter_are_missing_frames() {
        let shown: Vec<_> = [0, 1, 2, 5, 6, 10]
            .into_iter()
            .map(|c| picture(Some(c), 0))
            .collect();
        assert_eq!(missing_between(&shown), 2 + 3);
    }

    #[test]
    fn a_seek_or_a_picture_without_a_counter_starts_a_new_run() {
        let shown = [
            picture(Some(10), 0),
            picture(Some(11), 0),
            picture(Some(300), 1),
            picture(Some(301), 1),
            picture(None, 1),
            picture(Some(400), 1),
            picture(Some(402), 1),
        ];
        assert_eq!(missing_between(&shown), 1);
    }

    #[test]
    fn a_repeated_or_backwards_counter_is_not_a_negative_gap() {
        let shown = [
            picture(Some(5), 0),
            picture(Some(5), 0),
            picture(Some(3), 0),
        ];
        assert_eq!(missing_between(&shown), 0);
        assert_eq!(missing_between(&[]), 0);
    }

    #[test]
    fn fitting_letterboxes_and_pillarboxes_around_the_centre() {
        let bounds = Bounds::new(point(px(10.0), px(20.0)), size(px(800.0), px(600.0)));
        let wide = fit(bounds, 1920, 1080);
        assert!((f32::from(wide.size.width) - 800.0).abs() < 0.01);
        assert!((f32::from(wide.size.height) - 450.0).abs() < 0.01);
        assert!((f32::from(wide.origin.y) - 95.0).abs() < 0.01);
        let tall = fit(bounds, 1080, 1920);
        assert!((f32::from(tall.size.height) - 600.0).abs() < 0.01);
        assert!((f32::from(tall.size.width) - 337.5).abs() < 0.01);
        assert!((f32::from(tall.origin.x) - (10.0 + (800.0 - 337.5) / 2.0)).abs() < 0.01);
        let nothing = fit(bounds, 0, 10);
        assert_eq!(f32::from(nothing.size.width), 0.0);
        let hidden = fit(
            Bounds::new(point(px(0.0), px(0.0)), size(px(0.0), px(5.0))),
            4,
            3,
        );
        assert_eq!(f32::from(hidden.size.height), 0.0);
    }

    #[test]
    fn the_monotonic_clock_advances() {
        let first = monotonic_ns();
        std::thread::sleep(Duration::from_millis(2));
        assert!(monotonic_ns() > first);
    }

    #[test]
    fn painting_completes_only_the_picture_that_is_still_unpainted() {
        let mut log = VideoLog::default();
        log.painted(5, Duration::from_millis(1));
        assert!(log.shown.is_empty());
        log.shown.push(picture(Some(1), 0));
        log.painted(7, Duration::from_millis(2));
        log.painted(9, Duration::from_millis(3));
        assert_eq!(log.shown[0].painted_ns, 7);
        assert_eq!(log.shown[0].paint, Duration::from_millis(2));
    }
}
