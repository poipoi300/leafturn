//! The compositor every animated container shares (RFC 163).
//!
//! The canvas starts transparent black and holds straight RGBA. Drawing a
//! frame first settles the disposal the previous frame left owing, then
//! saves the area under the new frame when it will restore it, then blends
//! the frame in. GIF background colours and the WebP `ANIM` background are
//! ignored, as browsers and libwebp's reference animation decoder do:
//! background disposal clears to transparent black.

use lt_format_api::{Blend, Disposal, Limit, ProviderError};

/// A frame rectangle in canvas pixels, already clipped to the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// The part of a declared frame rectangle that lies on a canvas. GIF
    /// frames may extend past the logical screen; the rest is cut.
    pub fn clipped(x: u32, y: u32, width: u32, height: u32, canvas: (u32, u32)) -> Self {
        let right = x.saturating_add(width).min(canvas.0);
        let bottom = y.saturating_add(height).min(canvas.1);
        Self {
            x: x.min(canvas.0),
            y: y.min(canvas.1),
            width: right.saturating_sub(x),
            height: bottom.saturating_sub(y),
        }
    }

    fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// The composited animation canvas.
pub(super) struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    saved: Vec<u8>,
    owed: Option<(Rect, Disposal)>,
}

impl Canvas {
    /// A transparent canvas. The allocation is fallible so that a canvas the
    /// provider budgeted but the process cannot hold fails the call.
    pub fn new(width: u32, height: u32) -> Result<Self, ProviderError> {
        let bytes = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|pixels| pixels.checked_mul(4))
            .and_then(|bytes| usize::try_from(bytes).ok())
            .ok_or(ProviderError::LimitExceeded(Limit::Memory))?;
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(bytes)
            .map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?;
        pixels.resize(bytes, 0);
        Ok(Self {
            width,
            height,
            pixels,
            saved: Vec::new(),
            owed: None,
        })
    }

    /// Back to the state before the first frame.
    pub fn reset(&mut self) {
        self.pixels.fill(0);
        self.owed = None;
    }

    /// Tightly packed straight RGBA rows of the whole canvas.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Draws one frame. `frame` holds the declared frame's straight RGBA
    /// rows, `stride` bytes apart, and `clip` is that frame clipped to the
    /// canvas. Clipping only cuts a frame's right and bottom, so the rows
    /// that show start where the frame's own do; a frame wholly off the
    /// canvas draws nothing and owes no disposal.
    pub fn draw(
        &mut self,
        frame: &[u8],
        stride: usize,
        clip: Rect,
        blend: Blend,
        disposal: Disposal,
    ) {
        self.settle();
        if clip.is_empty() {
            return;
        }
        if disposal == Disposal::Previous {
            let area = clip.width as usize * clip.height as usize * 4;
            super::reserve_frame(&mut self.saved, area);
            for row in self.rows(clip) {
                self.saved.extend_from_slice(&self.pixels[row]);
            }
        }
        let canvas_stride = self.width as usize * 4;
        let span = clip.width as usize * 4;
        for line in 0..clip.height as usize {
            let source = &frame[line * stride..][..span];
            let start = (clip.y as usize + line) * canvas_stride + clip.x as usize * 4;
            let target = &mut self.pixels[start..start + span];
            match blend {
                Blend::Source => target.copy_from_slice(source),
                Blend::Over => {
                    let pairs = target.as_chunks_mut::<4>().0.iter_mut();
                    for (dst, src) in pairs.zip(source.as_chunks::<4>().0) {
                        over(dst, src);
                    }
                }
            }
        }
        self.owed = Some((clip, disposal));
    }

    /// Applies the disposal the last drawn frame left owing.
    fn settle(&mut self) {
        let Some((rect, disposal)) = self.owed.take() else {
            return;
        };
        if rect.is_empty() {
            return;
        }
        match disposal {
            Disposal::None => {}
            Disposal::Background => {
                for row in self.rows(rect) {
                    self.pixels[row].fill(0);
                }
            }
            Disposal::Previous => {
                let span = rect.width as usize * 4;
                for (row, line) in self.rows(rect).zip(self.saved.chunks_exact(span)) {
                    self.pixels[row].copy_from_slice(line);
                }
            }
        }
    }

    /// The byte range of each canvas row under `rect`.
    fn rows(&self, rect: Rect) -> impl Iterator<Item = std::ops::Range<usize>> + use<> {
        let stride = self.width as usize * 4;
        let (x, width) = (rect.x as usize * 4, rect.width as usize * 4);
        (rect.y as usize..(rect.y + rect.height) as usize).map(move |y| {
            let start = y * stride + x;
            start..start + width
        })
    }

    /// The canvas dimensions.
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// Porter-Duff source-over in straight alpha, rounded to the nearest value:
/// the formula of the APNG and WebP specifications.
fn over(dst: &mut [u8; 4], src: &[u8; 4]) {
    match src[3] {
        0 => {}
        255 => *dst = *src,
        alpha => {
            let source = u32::from(alpha) * 255;
            let below = u32::from(dst[3]) * (255 - u32::from(alpha));
            let total = source + below;
            for channel in 0..3 {
                let mixed =
                    u32::from(src[channel]) * source + u32::from(dst[channel]) * below + total / 2;
                dst[channel] = u8::try_from(mixed / total).expect("a weighted mean of bytes");
            }
            dst[3] = u8::try_from((total + 127) / 255).expect("alpha stays a byte");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const CLEAR: [u8; 4] = [0; 4];

    fn solid(color: [u8; 4], width: u32, height: u32) -> Vec<u8> {
        color.repeat((width * height) as usize)
    }

    fn pixel(canvas: &Canvas, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * canvas.size().0 + x) * 4) as usize;
        canvas.pixels()[at..at + 4].try_into().unwrap()
    }

    fn draw(canvas: &mut Canvas, color: [u8; 4], rect: Rect, blend: Blend, disposal: Disposal) {
        let frame = solid(color, rect.width, rect.height);
        canvas.draw(&frame, rect.width as usize * 4, rect, blend, disposal);
    }

    #[test]
    fn rectangles_lose_whatever_falls_outside_the_canvas() {
        assert_eq!(
            Rect::clipped(3, 1, 4, 4, (5, 3)),
            Rect {
                x: 3,
                y: 1,
                width: 2,
                height: 2
            }
        );
        assert!(Rect::clipped(9, 0, 4, 4, (5, 3)).is_empty());
        assert!(Rect::clipped(u32::MAX, u32::MAX, u32::MAX, 1, (5, 3)).is_empty());
    }

    #[test]
    fn each_disposal_settles_before_the_next_frame_draws() {
        let mut canvas = Canvas::new(4, 1).unwrap();
        let left = Rect {
            x: 0,
            y: 0,
            width: 2,
            height: 1,
        };
        let right = Rect { x: 2, ..left };
        draw(&mut canvas, RED, left, Blend::Source, Disposal::None);
        draw(
            &mut canvas,
            BLUE,
            right,
            Blend::Source,
            Disposal::Background,
        );
        assert_eq!(canvas.pixels(), [RED, RED, BLUE, BLUE].concat());
        // The blue frame cleared its own rectangle before this one drew.
        draw(
            &mut canvas,
            BLUE,
            Rect { width: 1, ..left },
            Blend::Over,
            Disposal::Previous,
        );
        assert_eq!(canvas.pixels(), [BLUE, RED, CLEAR, CLEAR].concat());
        // Previous restores the red pixel the last frame covered.
        draw(
            &mut canvas,
            RED,
            Rect {
                x: 3,
                width: 1,
                ..left
            },
            Blend::Over,
            Disposal::None,
        );
        assert_eq!(canvas.pixels(), [RED, RED, CLEAR, RED].concat());
        canvas.reset();
        assert_eq!(canvas.pixels(), [CLEAR; 4].concat());
        // An empty rectangle owes nothing.
        draw(
            &mut canvas,
            RED,
            Rect { width: 0, ..left },
            Blend::Source,
            Disposal::Background,
        );
        draw(&mut canvas, RED, left, Blend::Source, Disposal::None);
        assert_eq!(pixel(&canvas, 1, 0), RED);
        // A frame declared past the canvas edge draws nothing, but the
        // disposal the last frame owes still settles.
        draw(&mut canvas, BLUE, left, Blend::Source, Disposal::Background);
        let beyond = Rect::clipped(9, 5, 2, 2, canvas.size());
        canvas.draw(&solid(RED, 2, 2), 8, beyond, Blend::Source, Disposal::None);
        assert_eq!(canvas.pixels(), [CLEAR; 4].concat());
    }

    #[test]
    fn a_frame_hanging_off_the_canvas_draws_only_its_visible_part() {
        let mut canvas = Canvas::new(2, 2).unwrap();
        // A 2 by 2 frame declared at (1, 1): only its top-left pixel shows.
        let frame = [RED, BLUE, BLUE, BLUE].concat();
        let clip = Rect::clipped(1, 1, 2, 2, (2, 2));
        canvas.draw(&frame, 8, clip, Blend::Source, Disposal::None);
        assert_eq!(canvas.pixels(), [CLEAR, CLEAR, CLEAR, RED].concat());
    }

    #[test]
    fn source_over_follows_the_straight_alpha_formula() {
        let mut dst = [0, 0, 255, 255];
        over(&mut dst, &[255, 0, 0, 128]);
        assert_eq!(dst, [128, 0, 127, 255]);
        let mut clear = CLEAR;
        over(&mut clear, &[200, 100, 50, 64]);
        assert_eq!(
            clear,
            [200, 100, 50, 64],
            "over transparency keeps the source"
        );
        let mut half = [0, 0, 0, 128];
        over(&mut half, &[255, 255, 255, 128]);
        assert_eq!(half, [170, 170, 170, 192]);
        let mut kept = RED;
        over(&mut kept, &[0, 255, 0, 0]);
        assert_eq!(kept, RED, "a transparent source leaves the canvas");
    }

    #[test]
    fn an_unaddressable_canvas_is_a_memory_limit() {
        assert!(matches!(
            Canvas::new(u32::MAX, u32::MAX),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        ));
    }
}
