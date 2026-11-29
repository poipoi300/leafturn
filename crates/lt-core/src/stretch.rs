//! Physical-pixel sizing for a single page or a left-to-right spread.
//!
//! Follows NeeView 46.3's ContentSizeCalculator, PageFrame and
//! ViewPropertyControl at commit 686a433.

use crate::{geom::Rect, view_transform::rotation};

/// How a frame is sized against the viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StretchMode {
    /// Use native pixel dimensions and skip spread height equalization.
    ActualSize,
    /// Fit both axes inside the viewport.
    #[default]
    Fit,
    /// Cover the viewport on both axes.
    Fill,
    /// Make the frame's area equal to the viewport's area.
    MatchArea,
    /// Fit the viewport's height.
    FitHeight,
    /// Fit the viewport's width.
    FitWidth,
}

impl StretchMode {
    /// NeeView's forward cycle order.
    pub const ORDER: [Self; 6] = [
        Self::ActualSize,
        Self::Fit,
        Self::Fill,
        Self::MatchArea,
        Self::FitHeight,
        Self::FitWidth,
    ];
}

/// The eligible modes and wrap setting of a cycle command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StretchCycle {
    /// Return to the first eligible mode after the last.
    pub wrap: bool,
    /// Eligibility in [`StretchMode::ORDER`].
    pub enabled: [bool; 6],
}

impl StretchCycle {
    /// The reference cycle with every mode enabled.
    pub const ALL: Self = Self {
        wrap: true,
        enabled: [true; 6],
    };

    /// Advances in registry order, keeping the current mode at a dead end.
    #[must_use]
    pub fn next(self, current: StretchMode) -> StretchMode {
        self.step(StretchMode::ORDER.into_iter().zip(self.enabled), current)
    }

    /// Steps backward, skipping disabled presets and respecting the wrap setting.
    #[must_use]
    pub fn previous(self, current: StretchMode) -> StretchMode {
        self.step(
            StretchMode::ORDER.into_iter().zip(self.enabled).rev(),
            current,
        )
    }

    fn step(
        self,
        candidates: impl Iterator<Item = (StretchMode, bool)> + Clone,
        current: StretchMode,
    ) -> StretchMode {
        let after = candidates
            .clone()
            .skip_while(|&(mode, _)| mode != current)
            .skip(1);
        let wrapped = candidates.take_while(|&(mode, _)| self.wrap && mode != current);
        after
            .chain(wrapped)
            .find_map(|(mode, enabled)| enabled.then_some(mode))
            .unwrap_or(current)
    }
}

impl Default for StretchCycle {
    fn default() -> Self {
        Self::ALL
    }
}

/// Selected mode and the last non-actual mode used by a toggle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StretchSelection {
    mode: StretchMode,
    last_stretched: StretchMode,
}

impl StretchSelection {
    /// Starts with the selected mode and the default fallback for actual size.
    #[must_use]
    pub fn new(mode: StretchMode) -> Self {
        let mut selection = Self::default();
        selection.select(mode, false);
        selection
    }

    /// Active stretch mode.
    #[must_use]
    pub const fn mode(self) -> StretchMode {
        self.mode
    }

    /// Selects a mode. A toggle on the active mode switches between actual
    /// size and the last stretched mode.
    pub fn select(&mut self, mode: StretchMode, toggle: bool) {
        let mode = if toggle && self.mode == mode {
            if mode == StretchMode::ActualSize {
                self.last_stretched
            } else {
                StretchMode::ActualSize
            }
        } else {
            mode
        };
        self.mode = mode;
        if mode != StretchMode::ActualSize {
            self.last_stretched = mode;
        }
    }
}

/// Frame stretch limits, relative to native size and independent of base scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StretchPolicy {
    /// Which dimension or area controls sizing.
    pub mode: StretchMode,
    /// Permit the frame stretch to exceed 100%.
    pub allow_up: bool,
    /// Permit the frame stretch to fall below 100%.
    pub allow_down: bool,
}

impl Default for StretchPolicy {
    fn default() -> Self {
        Self {
            mode: StretchMode::Fit,
            allow_up: true,
            allow_down: true,
        }
    }
}

impl StretchPolicy {
    fn scale(self, width: f64, height: f64, viewport: Rect, angle: f64) -> f64 {
        let bounds = rotation(angle).map_rect_bounds(&Rect::from_size(width, height));
        let x = viewport.width() / bounds.width();
        let y = viewport.height() / bounds.height();
        let mut scale = match self.mode {
            StretchMode::ActualSize => return 1.0,
            StretchMode::Fit => x.min(y),
            StretchMode::Fill => x.max(y),
            StretchMode::MatchArea => {
                (viewport.width() * viewport.height() / (width * height)).sqrt()
            }
            StretchMode::FitHeight => y,
            StretchMode::FitWidth => x,
        };
        if !self.allow_up {
            scale = scale.min(1.0);
        }
        if !self.allow_down {
            scale = scale.max(1.0);
        }
        scale
    }

    /// Measures the frame in physical pixels. `margin` is an inset on every
    /// edge, and `overlap` is the seam overlap in a spread. Returns `None`
    /// when a page is empty or the inset leaves no canvas.
    #[must_use]
    pub fn measure(
        self,
        left: Rect,
        right: Option<Rect>,
        viewport: Rect,
        margin: f64,
        overlap: f64,
    ) -> Option<StretchFrame> {
        let canvas = viewport.inflate(-margin);
        if canvas.is_empty() || left.is_empty() || right.is_some_and(|page| page.is_empty()) {
            return None;
        }
        let h = right.map_or(left.height(), |right| left.height().max(right.height()));
        let normalize = |page: Rect| {
            let equalization = if self.mode == StretchMode::ActualSize {
                1.0
            } else {
                h / page.height()
            };
            (page, equalization)
        };
        let left = normalize(left);
        let right = right.map(normalize);
        let width =
            left.0.width() * left.1 + right.map_or(0.0, |(rect, scale)| rect.width() * scale);
        Some(StretchFrame {
            left,
            right,
            width,
            scale: self.scale(width, h, canvas, 0.0),
            automatic_angle: 0.0,
            height: h,
            overlap,
            canvas,
            policy: self,
        })
    }
}

/// The common physical-pixel plan before independent base and view scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StretchFrame {
    left: (Rect, f64),
    right: Option<(Rect, f64)>,
    width: f64,
    scale: f64,
    height: f64,
    overlap: f64,
    automatic_angle: f64,
    canvas: Rect,
    policy: StretchPolicy,
}

impl StretchFrame {
    /// Physical bounds after the margins have been applied.
    #[must_use]
    pub const fn canvas(self) -> Rect {
        self.canvas
    }

    /// Stretch policy this frame was measured with.
    #[must_use]
    pub const fn policy(self) -> StretchPolicy {
        self.policy
    }

    /// Automatic quarter-turn rotation applied to the frame, in degrees.
    #[must_use]
    pub const fn automatic_angle(self) -> f64 {
        self.automatic_angle
    }

    /// Size of the equal-height spread before stretch and auto-rotation.
    #[must_use]
    pub fn content_bounds(self) -> Rect {
        Rect::from_size(self.width, self.height)
    }

    /// Recomputes the base stretch with the frame's intrinsic quarter-turn.
    #[must_use]
    pub fn with_auto_rotation(mut self, degrees: f64) -> Self {
        self.automatic_angle = degrees;
        self.scale = self
            .policy
            .scale(self.width, self.height, self.canvas, degrees);
        self
    }

    /// The relative view transform requested by NeeView's ViewScaleStretch.
    /// The frame has already been stretched, and base scale is a separate transform.
    #[must_use]
    pub fn refit_scale(self) -> f64 {
        self.refit_scale_at(0.0)
    }

    /// Refit with the combined auto and manual angle.
    #[must_use]
    pub fn refit_scale_at(self, angle: f64) -> f64 {
        self.policy.scale(
            self.width * self.scale,
            self.height * self.scale,
            self.canvas,
            self.automatic_angle + angle,
        )
    }

    /// Places both pages about the same canvas center. Base and view scale
    /// are applied after frame stretch and its limits.
    #[must_use]
    pub fn place(self, base_scale: f64, view_scale: f64) -> (FittedPage, Option<FittedPage>) {
        let extra_scale = base_scale * view_scale;
        let frame_scale = self.scale * extra_scale;
        let center = self.canvas.center();
        let x = center.x - self.width * frame_scale * 0.5;
        let place = |(rect, equalization): (Rect, f64), x| {
            let scale = equalization * frame_scale;
            let w = rect.width() * scale;
            let half_height = rect.height() * scale * 0.5;
            FittedPage {
                destination: Rect::new(x, center.y - half_height, x + w, center.y + half_height),
                scale,
            }
        };
        let left = place(self.left, x);
        let right = self
            .right
            .map(|right| place(right, left.destination.max.x - self.overlap * extra_scale));
        (left, right)
    }
}

/// A placement in physical device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FittedPage {
    /// Destination in device pixels before clipping.
    pub destination: Rect,
    /// Vertical scale in device pixels per oriented source pixel.
    pub scale: f64,
}
