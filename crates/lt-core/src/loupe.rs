//! Pure magnifying glass (loupe) mode model: configuration, pan tracking,
//! magnification stepping, reset rules and device-space view transform.
//!
//! Follows NeeView 46.3 (commit 686a433): `LoupeConfig`, `MouseConfig`
//! (`LongButtonDownMode` / `LongButtonDownTime`), `LoupeContext`,
//! `LoupeDragTransformContext`, `LoupeTransform` and `LoupeTransformContext`.

use std::time::Duration;

use crate::{
    geom::{Affine, Point, Rect},
    stretch::FittedPage,
};

/// NeeView 46.3 `Loupe.MinimumScale` default.
pub const DEFAULT_MINIMUM_SCALE: f64 = 1.0;
/// NeeView 46.3 `Loupe.MaximumScale` default.
pub const DEFAULT_MAXIMUM_SCALE: f64 = 10.0;
/// NeeView 46.3 `Loupe.DefaultScale` default.
pub const DEFAULT_SCALE: f64 = 2.0;
/// NeeView 46.3 `Loupe.ScaleStep` default.
pub const DEFAULT_SCALE_STEP: f64 = 1.0;
/// NeeView 46.3 `Loupe.Speed` default.
pub const DEFAULT_SPEED: f64 = 1.0;
/// NeeView 46.3 `Mouse.LongButtonDownTime` default in milliseconds (`1.0` s).
pub const DEFAULT_LONG_BUTTON_DOWN_TIME_MS: f64 = 1_000.0;

/// Minimum allowed loupe magnification (`1.0`).
pub const MIN_SCALE: f64 = 1.0;
/// Maximum allowed loupe magnification (`20.0`).
pub const MAX_SCALE: f64 = 20.0;
/// Minimum allowed loupe magnification step (`0.1`).
pub const MIN_SCALE_STEP: f64 = 0.1;
/// Maximum allowed loupe magnification step (`5.0`).
pub const MAX_SCALE_STEP: f64 = 5.0;
/// Minimum allowed loupe pan speed multiplier (`0.0`).
pub const MIN_SPEED: f64 = 0.0;
/// Maximum allowed loupe pan speed multiplier (`10.0`).
pub const MAX_SPEED: f64 = 10.0;
/// Minimum allowed long-press hold time in seconds (`0.1` s).
pub const MIN_LONG_BUTTON_DOWN_TIME_SECS: f64 = 0.1;
/// Maximum allowed long-press hold time in seconds (`2.0` s).
pub const MAX_LONG_BUTTON_DOWN_TIME_SECS: f64 = 2.0;
/// Minimum allowed long-press hold time in milliseconds (`100.0` ms).
pub const MIN_LONG_BUTTON_DOWN_TIME_MS: f64 = 100.0;
/// Maximum allowed long-press hold time in milliseconds (`2000.0` ms).
pub const MAX_LONG_BUTTON_DOWN_TIME_MS: f64 = 2_000.0;

/// What holding a mouse button down on the page activates
/// (`Mouse.LongButtonDownMode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LongButtonDownMode {
    /// Long-pressing a mouse button does nothing special.
    None,
    /// Long-pressing a mouse button enters hold-to-zoom loupe mode.
    #[default]
    Loupe,
}

/// Why a [`LoupeConfig`] is not valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoupeConfigError {
    /// `minimum_scale` must be finite and within `1.0..=20.0`.
    InvalidMinimumScale,
    /// `maximum_scale` must be finite and within `1.0..=20.0`.
    InvalidMaximumScale,
    /// `minimum_scale` must not exceed `maximum_scale`.
    InvertedScaleBounds,
    /// `default_scale` must be finite and within `minimum_scale..=maximum_scale`.
    InvalidDefaultScale,
    /// `scale_step` must be finite and within `0.1..=5.0`.
    InvalidScaleStep,
    /// `speed` must be finite and within `0.0..=10.0`.
    InvalidSpeed,
    /// `long_button_down_time_ms` must be finite and within `100.0..=2000.0`.
    InvalidLongButtonDownTime,
}

/// Configuration for magnifying glass (loupe) mode and hold-to-zoom long press.
///
/// Defaults match NeeView 46.3 `LoupeConfig` and `MouseConfig`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoupeConfig {
    /// Starting magnification when loupe activates (`Loupe.DefaultScale`).
    pub default_scale: f64,
    /// Lowest magnification allowed (`Loupe.MinimumScale`).
    pub minimum_scale: f64,
    /// Highest magnification allowed (`Loupe.MaximumScale`).
    pub maximum_scale: f64,
    /// Magnification increment per wheel notch or scale command (`Loupe.ScaleStep`).
    pub scale_step: f64,
    /// Pointer movement multiplier while panning the magnified view (`Loupe.Speed`).
    pub speed: f64,
    /// Centre the point under the pointer in the viewport on entry (`Loupe.IsLoupeCenter`).
    pub is_loupe_center: bool,
    /// Let vertical wheel notches scale magnification while loupe is active
    /// (`Loupe.IsWheelScalingEnabled`).
    pub is_wheel_scaling_enabled: bool,
    /// Show the upper-right magnification badge while loupe is active
    /// (`Loupe.IsVisibleLoupeInfo`).
    pub is_visible_loupe_info: bool,
    /// Let Escape exit loupe mode (`Loupe.IsEscapeKeyEnabled`).
    pub is_escape_key_enabled: bool,
    /// Exit loupe mode when the visible page changes (`Loupe.IsResetByPageChanged`).
    pub is_reset_by_page_changed: bool,
    /// Reset magnification back to `default_scale` each time loupe enters
    /// (`Loupe.IsResetByRestart`).
    pub is_reset_by_restart: bool,
    /// Interpret loupe scale relative to the page's original pixel size rather
    /// than the current fitted view (`Loupe.IsBaseOnOriginal`).
    pub is_base_on_original: bool,
    /// Action triggered by holding a mouse button (`Mouse.LongButtonDownMode`).
    pub long_button_down_mode: LongButtonDownMode,
    /// Hold duration before long-press activates, in milliseconds
    /// (`Mouse.LongButtonDownTime * 1000`).
    pub long_button_down_time_ms: f64,
}

impl Default for LoupeConfig {
    fn default() -> Self {
        Self {
            default_scale: DEFAULT_SCALE,
            minimum_scale: DEFAULT_MINIMUM_SCALE,
            maximum_scale: DEFAULT_MAXIMUM_SCALE,
            scale_step: DEFAULT_SCALE_STEP,
            speed: DEFAULT_SPEED,
            is_loupe_center: false,
            is_wheel_scaling_enabled: true,
            is_visible_loupe_info: true,
            is_escape_key_enabled: true,
            is_reset_by_page_changed: true,
            is_reset_by_restart: false,
            is_base_on_original: false,
            long_button_down_mode: LongButtonDownMode::Loupe,
            long_button_down_time_ms: DEFAULT_LONG_BUTTON_DOWN_TIME_MS,
        }
    }
}

impl LoupeConfig {
    /// Checks that every numeric bound is finite, within NeeView's allowed
    /// range, and ordered (`minimum_scale <= default_scale <= maximum_scale`).
    ///
    /// # Errors
    ///
    /// Returns the first invalid field encountered.
    pub fn validate(&self) -> Result<(), LoupeConfigError> {
        if !(MIN_SCALE..=MAX_SCALE).contains(&self.minimum_scale) {
            return Err(LoupeConfigError::InvalidMinimumScale);
        }
        if !(MIN_SCALE..=MAX_SCALE).contains(&self.maximum_scale) {
            return Err(LoupeConfigError::InvalidMaximumScale);
        }
        if self.minimum_scale > self.maximum_scale {
            return Err(LoupeConfigError::InvertedScaleBounds);
        }
        if !(self.minimum_scale..=self.maximum_scale).contains(&self.default_scale) {
            return Err(LoupeConfigError::InvalidDefaultScale);
        }
        if !(MIN_SCALE_STEP..=MAX_SCALE_STEP).contains(&self.scale_step) {
            return Err(LoupeConfigError::InvalidScaleStep);
        }
        if !(MIN_SPEED..=MAX_SPEED).contains(&self.speed) {
            return Err(LoupeConfigError::InvalidSpeed);
        }
        if !(MIN_LONG_BUTTON_DOWN_TIME_MS..=MAX_LONG_BUTTON_DOWN_TIME_MS)
            .contains(&self.long_button_down_time_ms)
        {
            return Err(LoupeConfigError::InvalidLongButtonDownTime);
        }
        Ok(())
    }

    /// Validated `(min, max)` magnification bounds within `1.0..=20.0` with
    /// `min <= max`. Non-finite or non-positive values fall back to upstream
    /// defaults.
    #[must_use]
    pub fn scale_bounds(&self) -> (f64, f64) {
        let min =
            positive_or(self.minimum_scale, DEFAULT_MINIMUM_SCALE).clamp(MIN_SCALE, MAX_SCALE);
        let max = positive_or(self.maximum_scale, DEFAULT_MAXIMUM_SCALE)
            .clamp(MIN_SCALE, MAX_SCALE)
            .max(min);
        (min, max)
    }

    /// Default magnification clamped to [`Self::scale_bounds`].
    #[must_use]
    pub fn clamped_default_scale(&self) -> f64 {
        let (min, max) = self.scale_bounds();
        positive_or(self.default_scale, DEFAULT_SCALE).clamp(min, max)
    }

    /// Clamps `scale` into [`Self::scale_bounds`], replacing non-finite or
    /// non-positive inputs with [`Self::clamped_default_scale`].
    #[must_use]
    pub fn clamped_scale(&self, scale: f64) -> f64 {
        let (min, max) = self.scale_bounds();
        if is_positive_finite(scale) {
            scale.clamp(min, max)
        } else {
            self.clamped_default_scale()
        }
    }

    /// Positive finite scale increment within `0.1..=5.0`, falling back to
    /// [`DEFAULT_SCALE_STEP`].
    #[must_use]
    pub fn effective_scale_step(&self) -> f64 {
        positive_or(self.scale_step, DEFAULT_SCALE_STEP).clamp(MIN_SCALE_STEP, MAX_SCALE_STEP)
    }

    /// Non-negative finite pan speed multiplier within `0.0..=10.0`, falling
    /// back to [`DEFAULT_SPEED`].
    #[must_use]
    pub fn effective_speed(&self) -> f64 {
        if is_non_negative_finite(self.speed) {
            self.speed.clamp(MIN_SPEED, MAX_SPEED)
        } else {
            DEFAULT_SPEED
        }
    }

    /// Hold delay as a [`Duration`] within `100..=2000` ms, guarding
    /// non-finite, zero, negative or overflowing millisecond values.
    #[must_use]
    pub fn long_button_down_duration(&self) -> Duration {
        let ms = positive_or(
            self.long_button_down_time_ms,
            DEFAULT_LONG_BUTTON_DOWN_TIME_MS,
        )
        .clamp(MIN_LONG_BUTTON_DOWN_TIME_MS, MAX_LONG_BUTTON_DOWN_TIME_MS);
        Duration::from_secs_f64(ms / 1_000.0)
    }

    /// Whether holding a mouse button should activate loupe mode.
    #[must_use]
    pub const fn hold_to_zoom_enabled(&self) -> bool {
        matches!(self.long_button_down_mode, LongButtonDownMode::Loupe)
    }
}

/// How the active loupe session was entered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoupeActivation {
    /// Entered by holding a mouse button past the long-press delay; exits on
    /// button release.
    Hold,
    /// Entered via command (`ToggleIsLoupe` / `LoupeOn`); persists until
    /// toggled off, Escape or a page change.
    Toggle,
}

/// Device-space transform applied on top of the underlying page view while
/// loupe mode is active.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoupeTransform {
    /// Effective magnification multiplier relative to the current rendered view.
    pub scale: f64,
    /// Translation in device pixels applied before scaling about the viewport centre.
    pub translation: Point,
    /// Combined device-space affine map (`translate(-centre + translation) -> scale -> translate(centre)`).
    pub map: Affine,
}

impl LoupeTransform {
    /// Applies this pure scale-and-translation loupe map to a [`FittedPage`]
    /// so the direct tile path requests high-resolution tiles at the effective
    /// loupe magnification.
    #[must_use]
    pub fn apply_to_fitted(self, fitted: FittedPage) -> FittedPage {
        let min = self.map.apply(fitted.destination.min);
        let max = self.map.apply(fitted.destination.max);
        FittedPage {
            destination: Rect::new(min.x, min.y, max.x, max.y),
            scale: fitted.scale * self.scale,
        }
    }
}

/// Pure runtime state machine for magnifying glass (loupe) mode.
///
/// The loupe overlays a temporary device-space transform without mutating the
/// page's underlying [`crate::view_transform::ViewTransform`] or
/// [`crate::pan_zoom::PanZoom`] state, so exiting always restores the prior
/// view verbatim.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoupeState {
    active: Option<LoupeActivation>,
    scale: f64,
    entry_scale: f64,
    anchor: Point,
    cursor: Point,
}

impl Default for LoupeState {
    fn default() -> Self {
        Self::new(&LoupeConfig::default())
    }
}

impl LoupeState {
    /// Creates an inactive loupe seeded with `config`'s default magnification.
    #[must_use]
    pub fn new(config: &LoupeConfig) -> Self {
        let scale = config.clamped_default_scale();
        Self {
            active: None,
            scale,
            entry_scale: scale,
            anchor: Point::default(),
            cursor: Point::default(),
        }
    }

    /// Whether loupe mode is currently active.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// How the current loupe session was entered, if active.
    #[must_use]
    pub const fn activation(&self) -> Option<LoupeActivation> {
        self.active
    }

    /// Whether loupe mode is active in hold-to-zoom mode.
    #[must_use]
    pub const fn is_hold(&self) -> bool {
        matches!(self.active, Some(LoupeActivation::Hold))
    }

    /// The configured/stepped logical magnification (shown in the `×` badge).
    #[must_use]
    pub const fn scale(&self) -> f64 {
        self.scale
    }

    /// Formatted magnification indicator text (e.g., `×2.0`), matching NeeView's
    /// `LoupeInfo` badge.
    #[must_use]
    pub fn format_indicator(&self) -> String {
        format!("×{:.1}", self.scale)
    }

    /// Whether the on-screen magnification badge should be visible.
    #[must_use]
    pub const fn should_show_indicator(&self, config: &LoupeConfig) -> bool {
        self.is_active() && config.is_visible_loupe_info
    }

    /// Enters loupe mode anchored at `cursor` within `viewport`.
    pub fn enter(
        &mut self,
        config: &LoupeConfig,
        activation: LoupeActivation,
        cursor: Point,
        viewport: Rect,
    ) {
        self.on_restart(config);
        self.scale = config.clamped_scale(self.scale);
        self.entry_scale = self.scale;

        let centre = finite_point_or(viewport.center(), Point::default());
        let anchor = finite_point_or(cursor, centre);
        self.anchor = anchor;
        self.cursor = anchor;
        self.active = Some(activation);
    }

    /// Exits loupe mode, leaving the last scale intact for future sessions when
    /// `is_reset_by_restart` is false. Returns whether loupe was active.
    pub fn exit(&mut self) -> bool {
        self.active.take().is_some()
    }

    /// Updates the tracked pointer position in device pixels while active.
    /// Returns whether the position changed.
    pub fn move_pointer(&mut self, cursor: Point) -> bool {
        if !self.is_active() || !cursor.x.is_finite() || !cursor.y.is_finite() {
            return false;
        }
        if self.cursor == cursor {
            return false;
        }
        self.cursor = cursor;
        true
    }

    /// Increases magnification by `steps * scale_step`, clamped to
    /// `[minimum_scale, maximum_scale]`. Returns whether the scale changed.
    pub fn scale_up(&mut self, config: &LoupeConfig, steps: u32) -> bool {
        if !self.is_active() || steps == 0 {
            return false;
        }
        let step = config.effective_scale_step();
        let next = round_scale(self.scale + step * f64::from(steps));
        self.set_clamped_scale(config, next)
    }

    /// Decreases magnification by `steps * scale_step`, clamped to
    /// `[minimum_scale, maximum_scale]`. Returns whether the scale changed.
    pub fn scale_down(&mut self, config: &LoupeConfig, steps: u32) -> bool {
        if !self.is_active() || steps == 0 {
            return false;
        }
        let step = config.effective_scale_step();
        let next = round_scale(self.scale - step * f64::from(steps));
        self.set_clamped_scale(config, next)
    }

    /// Applies signed wheel notches (positive zooms in, negative zooms out).
    pub fn scale_by_notches(&mut self, config: &LoupeConfig, notches: i32) -> bool {
        match notches.cmp(&0) {
            std::cmp::Ordering::Greater => self.scale_up(config, notches.unsigned_abs()),
            std::cmp::Ordering::Less => self.scale_down(config, notches.unsigned_abs()),
            std::cmp::Ordering::Equal => false,
        }
    }

    /// Handles a page change: exits loupe when `is_reset_by_page_changed` is on.
    /// Returns whether loupe exited.
    pub fn on_page_changed(&mut self, config: &LoupeConfig) -> bool {
        if self.is_active() && config.is_reset_by_page_changed {
            self.exit()
        } else {
            false
        }
    }

    /// Handles a loupe restart: resets scale to `default_scale` when
    /// `is_reset_by_restart` is on.
    pub fn on_restart(&mut self, config: &LoupeConfig) {
        if config.is_reset_by_restart {
            self.scale = config.clamped_default_scale();
        }
    }

    /// Handles Escape: exits loupe when `is_escape_key_enabled` is on.
    /// Returns whether Escape was consumed.
    pub fn on_escape(&mut self, config: &LoupeConfig) -> bool {
        if self.is_active() && config.is_escape_key_enabled {
            self.exit()
        } else {
            false
        }
    }

    /// Re-clamps the current scale after a live settings edit.
    pub fn on_config_changed(&mut self, config: &LoupeConfig) {
        self.scale = config.clamped_scale(self.scale);
        self.entry_scale = config.clamped_scale(self.entry_scale);
    }

    /// Effective magnification multiplier relative to the current rendered view.
    ///
    /// When `is_base_on_original` is false, this is [`Self::scale`].
    /// When true, this divides by `base_display_scale` so the effective scale on
    /// screen equals `self.scale` relative to the image's original pixel size.
    #[must_use]
    pub fn fixed_scale(&self, config: &LoupeConfig, base_display_scale: f64) -> f64 {
        let scale = config.clamped_scale(self.scale);
        if config.is_base_on_original {
            let base = positive_or(base_display_scale, 1.0);
            let relative = scale / base;
            if is_positive_finite(relative) {
                relative
            } else {
                scale
            }
        } else {
            scale
        }
    }

    /// Computes the active loupe's device-space transform, or `None` when
    /// inactive, `viewport` is empty, or the resulting affine map would have a
    /// non-finite or zero scale.
    #[must_use]
    pub fn transform(
        &self,
        config: &LoupeConfig,
        viewport: Rect,
        base_display_scale: f64,
    ) -> Option<LoupeTransform> {
        if !self.is_active() || viewport.is_empty() {
            return None;
        }
        let centre = viewport.center();
        if !centre.x.is_finite() || !centre.y.is_finite() {
            return None;
        }
        let resolve_effective = |logical: f64| -> Option<f64> {
            if config.is_base_on_original {
                if !is_positive_finite(base_display_scale) {
                    return None;
                }
                let relative = logical / base_display_scale;
                is_positive_finite(relative).then_some(relative)
            } else {
                Some(logical)
            }
        };
        let scale = resolve_effective(config.clamped_scale(self.scale))?;
        let entry_scale = resolve_effective(config.clamped_scale(self.entry_scale))?;
        // Compute base offset against the live viewport centre and the latched
        // entry magnification so resizing or toggling side panels holds the
        // entry anchor stationary, while subsequent magnification steps scale
        // about the viewport centre (matching NeeView and RFC 0150).
        let offset = Point::new(self.anchor.x - centre.x, self.anchor.y - centre.y);
        let base_point = if config.is_loupe_center {
            Point::new(-offset.x, -offset.y)
        } else {
            Point::new(
                -offset.x + offset.x / entry_scale,
                -offset.y + offset.y / entry_scale,
            )
        };
        let speed = config.effective_speed();
        let dx = (self.cursor.x - self.anchor.x) * speed;
        let dy = (self.cursor.y - self.anchor.y) * speed;
        // Keep full floating-point precision before scaling so high magnifications
        // (e.g. ×10–×20) do not amplify pre-scale rounding error at the anchor.
        let translation = Point::new(base_point.x - dx, base_point.y - dy);
        if !translation.x.is_finite() || !translation.y.is_finite() {
            return None;
        }
        let map = Affine::translate(-centre.x + translation.x, -centre.y + translation.y)
            .then(Affine::scale(scale, scale))
            .then(Affine::translate(centre.x, centre.y));
        if !is_finite_affine(map) || !is_positive_finite(map.mean_scale()) {
            return None;
        }
        Some(LoupeTransform {
            scale,
            translation,
            map,
        })
    }

    fn set_clamped_scale(&mut self, config: &LoupeConfig, candidate: f64) -> bool {
        let (min, max) = config.scale_bounds();
        let clamped = if candidate.is_finite() {
            candidate.clamp(min, max)
        } else if candidate.is_sign_positive() {
            max
        } else {
            min
        };
        if (clamped - self.scale).abs() <= f64::EPSILON {
            return false;
        }
        self.scale = clamped;
        true
    }
}

fn is_positive_finite(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

fn is_non_negative_finite(value: f64) -> bool {
    value.is_finite() && value >= 0.0
}

fn is_finite_affine(map: Affine) -> bool {
    map.a.is_finite()
        && map.b.is_finite()
        && map.c.is_finite()
        && map.d.is_finite()
        && map.e.is_finite()
        && map.f.is_finite()
}

fn positive_or(value: f64, fallback: f64) -> f64 {
    if is_positive_finite(value) {
        value
    } else {
        fallback
    }
}

fn finite_point_or(point: Point, fallback: Point) -> Point {
    if point.x.is_finite() && point.y.is_finite() {
        point
    } else {
        fallback
    }
}

/// Rounds to 5 decimal places as NeeView's `AppMath.Round` does, avoiding
/// binary floating-point drift across fractional `ScaleStep` increments.
fn round_scale(value: f64) -> f64 {
    (value * 100_000.0).round_ties_even() / 100_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        frame::{PlanOptions, View, plan_frame},
        pyramid::{Pyramid, TileGrid},
        stretch::StretchPolicy,
    };

    const VIEWPORT: Rect = Rect::new(0.0, 0.0, 1000.0, 800.0);

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn defaults_match_neeview_46_3() {
        let config = LoupeConfig::default();
        assert_eq!(config.default_scale, 2.0);
        assert_eq!(config.minimum_scale, 1.0);
        assert_eq!(config.maximum_scale, 10.0);
        assert_eq!(config.scale_step, 1.0);
        assert_eq!(config.speed, 1.0);
        assert!(!config.is_loupe_center);
        assert!(config.is_wheel_scaling_enabled);
        assert!(config.is_visible_loupe_info);
        assert!(config.is_escape_key_enabled);
        assert!(config.is_reset_by_page_changed);
        assert!(!config.is_reset_by_restart);
        assert!(!config.is_base_on_original);
        assert_eq!(config.long_button_down_mode, LongButtonDownMode::Loupe);
        assert_eq!(config.long_button_down_time_ms, 1_000.0);
        assert_eq!(config.long_button_down_duration(), Duration::from_secs(1));
        assert!(config.hold_to_zoom_enabled());
        assert_eq!(config.validate(), Ok(()));
    }

    #[test]
    fn validation_rejects_nan_inf_zero_and_negative_bounds() {
        for bad in [
            0.0,
            -1.0,
            0.5,
            20.5,
            1e200,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            assert_eq!(
                LoupeConfig {
                    minimum_scale: bad,
                    ..LoupeConfig::default()
                }
                .validate(),
                Err(LoupeConfigError::InvalidMinimumScale)
            );
            assert_eq!(
                LoupeConfig {
                    maximum_scale: bad,
                    ..LoupeConfig::default()
                }
                .validate(),
                Err(LoupeConfigError::InvalidMaximumScale)
            );
            assert_eq!(
                LoupeConfig {
                    default_scale: bad,
                    ..LoupeConfig::default()
                }
                .validate(),
                Err(LoupeConfigError::InvalidDefaultScale)
            );
        }
        // Inverted bounds (min > max) and default outside [min, max] are rejected.
        assert_eq!(
            LoupeConfig {
                minimum_scale: 8.0,
                maximum_scale: 2.0,
                default_scale: 5.0,
                ..LoupeConfig::default()
            }
            .validate(),
            Err(LoupeConfigError::InvertedScaleBounds)
        );
        assert_eq!(
            LoupeConfig {
                minimum_scale: 4.0,
                default_scale: 2.0,
                maximum_scale: 8.0,
                ..LoupeConfig::default()
            }
            .validate(),
            Err(LoupeConfigError::InvalidDefaultScale)
        );
        assert_eq!(
            LoupeConfig {
                minimum_scale: 1.0,
                default_scale: 12.0,
                maximum_scale: 10.0,
                ..LoupeConfig::default()
            }
            .validate(),
            Err(LoupeConfigError::InvalidDefaultScale)
        );
        for bad in [
            0.0,
            -1.0,
            0.05,
            5.1,
            1e200,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            assert_eq!(
                LoupeConfig {
                    scale_step: bad,
                    ..LoupeConfig::default()
                }
                .validate(),
                Err(LoupeConfigError::InvalidScaleStep)
            );
        }
        for bad in [
            0.0,
            -1.0,
            50.0,
            2_001.0,
            1e200,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            assert_eq!(
                LoupeConfig {
                    long_button_down_time_ms: bad,
                    ..LoupeConfig::default()
                }
                .validate(),
                Err(LoupeConfigError::InvalidLongButtonDownTime)
            );
        }
        // Speed allows 0.0..=10.0 (0.0 freezes pan) and rejects out-of-range/NaN/Inf.
        for ok in [0.0, 10.0] {
            assert_eq!(
                LoupeConfig {
                    speed: ok,
                    ..LoupeConfig::default()
                }
                .validate(),
                Ok(())
            );
        }
        for bad in [
            -0.1,
            10.1,
            1e200,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            assert_eq!(
                LoupeConfig {
                    speed: bad,
                    ..LoupeConfig::default()
                }
                .validate(),
                Err(LoupeConfigError::InvalidSpeed)
            );
        }
    }

    #[test]
    fn sanitization_guards_invalid_and_inverted_config_bounds() {
        let broken = LoupeConfig {
            default_scale: f64::NAN,
            minimum_scale: 8.0,
            maximum_scale: 4.0,
            scale_step: 0.0,
            speed: f64::INFINITY,
            long_button_down_time_ms: f64::NEG_INFINITY,
            ..LoupeConfig::default()
        };
        assert_eq!(broken.scale_bounds(), (8.0, 8.0));
        assert_eq!(broken.clamped_default_scale(), 8.0);
        assert_eq!(broken.clamped_scale(f64::NAN), 8.0);
        assert_eq!(broken.clamped_scale(0.0), 8.0);
        assert_eq!(broken.effective_scale_step(), DEFAULT_SCALE_STEP);
        assert_eq!(broken.effective_speed(), DEFAULT_SPEED);
        assert_eq!(broken.long_button_down_duration(), Duration::from_secs(1));

        let huge = LoupeConfig {
            default_scale: 1e200,
            maximum_scale: 1e200,
            scale_step: 1e200,
            speed: 1e200,
            long_button_down_time_ms: f64::MAX,
            ..LoupeConfig::default()
        };
        assert_eq!(huge.scale_bounds(), (1.0, MAX_SCALE));
        assert_eq!(huge.clamped_default_scale(), MAX_SCALE);
        assert_eq!(huge.effective_scale_step(), MAX_SCALE_STEP);
        assert_eq!(huge.effective_speed(), MAX_SPEED);
        assert_eq!(huge.long_button_down_duration(), Duration::from_secs(2));
    }

    #[test]
    fn enter_keeps_point_under_cursor_or_centers_it_according_to_is_loupe_center() {
        let cursor = Point::new(700.0, 260.0);

        // Default (is_loupe_center = false): point under cursor stays under cursor.
        let config = LoupeConfig::default();
        let mut loupe = LoupeState::new(&config);
        loupe.enter(&config, LoupeActivation::Hold, cursor, VIEWPORT);
        let transform = loupe.transform(&config, VIEWPORT, 1.0).unwrap();
        let mapped = transform.map.apply(cursor);
        assert!(
            close(mapped.x, cursor.x),
            "mapped.x={} cursor.x={}",
            mapped.x,
            cursor.x
        );
        assert!(
            close(mapped.y, cursor.y),
            "mapped.y={} cursor.y={}",
            mapped.y,
            cursor.y
        );

        // is_loupe_center = true: point under cursor moves to viewport centre.
        let centered = LoupeConfig {
            is_loupe_center: true,
            ..config
        };
        let mut loupe = LoupeState::new(&centered);
        loupe.enter(&centered, LoupeActivation::Toggle, cursor, VIEWPORT);
        let transform = loupe.transform(&centered, VIEWPORT, 1.0).unwrap();
        let mapped = transform.map.apply(cursor);
        assert!(close(mapped.x, VIEWPORT.center().x));
        assert!(close(mapped.y, VIEWPORT.center().y));
    }

    #[test]
    fn anchor_stays_exact_at_high_magnification_without_rounding_drift() {
        let cursor = Point::new(333.3, 217.7);
        for scale in [10.0, 20.0] {
            let config = LoupeConfig {
                default_scale: scale,
                maximum_scale: MAX_SCALE,
                is_loupe_center: false,
                ..LoupeConfig::default()
            };
            let mut loupe = LoupeState::new(&config);
            loupe.enter(&config, LoupeActivation::Toggle, cursor, VIEWPORT);
            let transform = loupe.transform(&config, VIEWPORT, 1.0).unwrap();
            let mapped = transform.map.apply(cursor);
            assert!(
                (mapped.x - cursor.x).abs() < 1e-3,
                "scale={scale}: mapped.x={} cursor.x={}",
                mapped.x,
                cursor.x
            );
            assert!(
                (mapped.y - cursor.y).abs() < 1e-3,
                "scale={scale}: mapped.y={} cursor.y={}",
                mapped.y,
                cursor.y
            );
        }
    }

    #[test]
    fn viewport_resize_or_panel_shift_keeps_anchor_stationary() {
        let anchor = Point::new(310.5, 240.25);
        let resized = Rect::new(0.0, 0.0, 740.0, 800.0);

        // Uncentered: anchor stays pinned at the exact same device point across
        // viewport resizes or side-panel toggles (no (1 - scale) * delta_c jump).
        let config = LoupeConfig {
            default_scale: 4.0,
            is_loupe_center: false,
            ..LoupeConfig::default()
        };
        let mut loupe = LoupeState::new(&config);
        loupe.enter(&config, LoupeActivation::Toggle, anchor, VIEWPORT);
        let before = loupe.transform(&config, VIEWPORT, 1.0).unwrap();
        let after = loupe.transform(&config, resized, 1.0).unwrap();
        let mapped_before = before.map.apply(anchor);
        let mapped_after = after.map.apply(anchor);
        assert!(close(mapped_before.x, anchor.x));
        assert!(close(mapped_before.y, anchor.y));
        assert!(close(mapped_after.x, anchor.x));
        assert!(close(mapped_after.y, anchor.y));

        // Centered: anchor follows the live viewport centre cleanly.
        let centered = LoupeConfig {
            is_loupe_center: true,
            ..config
        };
        let mut loupe = LoupeState::new(&centered);
        loupe.enter(&centered, LoupeActivation::Toggle, anchor, VIEWPORT);
        let after_centered = loupe.transform(&centered, resized, 1.0).unwrap();
        let mapped_center = after_centered.map.apply(anchor);
        assert!(close(mapped_center.x, resized.center().x));
        assert!(close(mapped_center.y, resized.center().y));
    }

    #[test]
    fn magnification_step_scales_about_viewport_centre_from_entry_anchor() {
        let centre = VIEWPORT.center();
        let offset = Point::new(200.0, -75.0);
        let anchor = Point::new(centre.x + offset.x, centre.y + offset.y);
        let config = LoupeConfig {
            default_scale: 2.0,
            scale_step: 2.0,
            maximum_scale: 10.0,
            is_loupe_center: false,
            ..LoupeConfig::default()
        };
        let mut loupe = LoupeState::new(&config);
        loupe.enter(&config, LoupeActivation::Toggle, anchor, VIEWPORT);

        // On entry at ×2, the anchor stays fixed under the cursor.
        let at_entry = loupe.transform(&config, VIEWPORT, 1.0).unwrap();
        let mapped_entry = at_entry.map.apply(anchor);
        assert!(close(mapped_entry.x, anchor.x));
        assert!(close(mapped_entry.y, anchor.y));

        // Stepping to ×4 scales about the viewport centre: centre + (4 / 2) * offset.
        assert!(loupe.scale_up(&config, 1));
        assert_eq!(loupe.scale(), 4.0);
        let at_four = loupe.transform(&config, VIEWPORT, 1.0).unwrap();
        let mapped_four = at_four.map.apply(anchor);
        assert!(close(mapped_four.x, centre.x + 2.0 * offset.x));
        assert!(close(mapped_four.y, centre.y + 2.0 * offset.y));

        // With is_base_on_original, refitting base_display_scale still preserves
        // the centre-relative ratio (new / old) cleanly.
        let orig = LoupeConfig {
            is_base_on_original: true,
            ..config
        };
        let at_refit = loupe.transform(&orig, VIEWPORT, 0.5).unwrap();
        let mapped_refit = at_refit.map.apply(anchor);
        assert!(close(mapped_refit.x, centre.x + 2.0 * offset.x));
        assert!(close(mapped_refit.y, centre.y + 2.0 * offset.y));
    }

    #[test]
    fn transform_rejects_overflowing_or_non_finite_scale_without_panicking_pyramid() {
        let original = LoupeConfig {
            is_base_on_original: true,
            ..LoupeConfig::default()
        };
        let mut loupe = LoupeState::new(&original);
        loupe.enter(
            &original,
            LoupeActivation::Toggle,
            VIEWPORT.center(),
            VIEWPORT,
        );

        // Zero, negative, NaN, infinite, subnormal, and mean_scale-overflowing
        // base_display_scale values return None instead of producing an inf affine.
        for bad_base in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e-308, 1e-200] {
            assert_eq!(
                loupe.transform(&original, VIEWPORT, bad_base),
                None,
                "base_display_scale={bad_base} must not produce a transform"
            );
        }

        // Unvalidated huge struct values clamp to MAX_SCALE and never panic Pyramid::select_level.
        let huge = LoupeConfig {
            default_scale: 1e200,
            maximum_scale: 1e200,
            ..LoupeConfig::default()
        };
        let mut huge_loupe = LoupeState::new(&huge);
        huge_loupe.enter(&huge, LoupeActivation::Hold, VIEWPORT.center(), VIEWPORT);
        let t = huge_loupe.transform(&huge, VIEWPORT, 1.0).unwrap();
        assert_eq!(t.scale, MAX_SCALE);
        let pyramid = Pyramid::new(4000, 3200, TileGrid::new(512, 2));
        let view = View {
            source_to_device: t.map,
            viewport: VIEWPORT,
        };
        assert_eq!(
            pyramid.select_level(view.source_per_device(), None, 0.15),
            0
        );
    }

    #[test]
    fn pointer_movement_pans_scaled_by_speed_and_exit_restores_none() {
        let config = LoupeConfig {
            speed: 2.5,
            ..LoupeConfig::default()
        };
        let mut loupe = LoupeState::new(&config);
        let start = VIEWPORT.center();
        loupe.enter(&config, LoupeActivation::Hold, start, VIEWPORT);
        assert!(loupe.is_hold());
        assert!(
            !loupe.move_pointer(start),
            "unchanged pointer returns false"
        );
        assert!(
            !loupe.move_pointer(Point::new(f64::NAN, 10.0)),
            "NaN ignored"
        );

        assert!(loupe.move_pointer(Point::new(start.x + 20.0, start.y - 10.0)));
        let transform = loupe.transform(&config, VIEWPORT, 1.0).unwrap();
        // Moving cursor right (+20) shifts content left by -20 * speed = -50 pre-scale.
        assert_eq!(transform.translation, Point::new(-50.0, 25.0));
        assert_eq!(transform.scale, 2.0);
        // At scale 2.0, viewport centre shifts by (-100, +50) device pixels.
        let mapped_centre = transform.map.apply(start);
        assert_eq!(mapped_centre, Point::new(start.x - 100.0, start.y + 50.0));

        assert!(loupe.exit());
        assert!(!loupe.exit(), "second exit is a no-op");
        assert!(!loupe.is_active());
        assert_eq!(loupe.transform(&config, VIEWPORT, 1.0), None);
    }

    #[test]
    fn scale_stepping_clamps_to_bounds_and_avoids_float_drift() {
        let config = LoupeConfig {
            default_scale: 2.0,
            minimum_scale: 1.5,
            maximum_scale: 3.0,
            scale_step: 0.3,
            ..LoupeConfig::default()
        };
        let mut loupe = LoupeState::new(&config);
        assert!(
            !loupe.scale_up(&config, 1),
            "inactive ignores scale changes"
        );
        assert!(!loupe.scale_down(&config, 1));

        loupe.enter(
            &config,
            LoupeActivation::Toggle,
            VIEWPORT.center(),
            VIEWPORT,
        );
        assert_eq!(loupe.format_indicator(), "×2.0");
        assert!(loupe.scale_by_notches(&config, 1));
        assert_eq!(loupe.scale(), 2.3);
        assert_eq!(loupe.format_indicator(), "×2.3");
        assert!(loupe.scale_by_notches(&config, 10));
        assert_eq!(loupe.scale(), 3.0);
        assert!(!loupe.scale_up(&config, 1), "already at maximum");
        assert!(!loupe.scale_by_notches(&config, 0));

        assert!(loupe.scale_by_notches(&config, -2));
        assert_eq!(loupe.scale(), 2.4);
        assert!(loupe.scale_down(&config, 10));
        assert_eq!(loupe.scale(), 1.5);
        assert!(!loupe.scale_down(&config, 1), "already at minimum");
    }

    #[test]
    fn base_on_original_divides_by_current_display_scale() {
        let relative = LoupeConfig::default();
        let original = LoupeConfig {
            is_base_on_original: true,
            ..relative
        };
        let mut loupe = LoupeState::new(&relative);
        loupe.enter(
            &relative,
            LoupeActivation::Toggle,
            VIEWPORT.center(),
            VIEWPORT,
        );
        // Relative to viewport: ×2.0 applies 2.0x over the current 0.5x view (= 1.0x original).
        assert_eq!(loupe.fixed_scale(&relative, 0.5), 2.0);
        // Base on original: ×2.0 targets 2.0x original, so 4.0x over the current 0.5x view.
        assert_eq!(loupe.fixed_scale(&original, 0.5), 4.0);
        // Zero/NaN base scale safely falls back to 1.0.
        assert_eq!(loupe.fixed_scale(&original, 0.0), 2.0);
        assert_eq!(loupe.fixed_scale(&original, f64::NAN), 2.0);
    }

    #[test]
    fn restart_page_change_escape_and_indicator_rules_follow_config() {
        let mut config = LoupeConfig {
            is_reset_by_restart: false,
            is_reset_by_page_changed: true,
            is_escape_key_enabled: true,
            is_visible_loupe_info: true,
            ..LoupeConfig::default()
        };
        let mut loupe = LoupeState::new(&config);
        assert!(!loupe.should_show_indicator(&config));

        loupe.enter(
            &config,
            LoupeActivation::Toggle,
            VIEWPORT.center(),
            VIEWPORT,
        );
        assert!(loupe.should_show_indicator(&config));
        assert!(loupe.scale_up(&config, 2));
        assert_eq!(loupe.scale(), 4.0);

        // Escape exits when enabled.
        assert!(loupe.on_escape(&config));
        assert!(!loupe.is_active());
        assert!(!loupe.should_show_indicator(&config));

        // Re-entering with is_reset_by_restart = false remembers 4.0.
        loupe.enter(
            &config,
            LoupeActivation::Toggle,
            VIEWPORT.center(),
            VIEWPORT,
        );
        assert_eq!(loupe.scale(), 4.0);

        // Escape disabled leaves loupe active.
        config.is_escape_key_enabled = false;
        assert!(!loupe.on_escape(&config));
        assert!(loupe.is_active());

        // Page change exits when is_reset_by_page_changed = true.
        assert!(loupe.on_page_changed(&config));
        assert!(!loupe.is_active());

        // With is_reset_by_restart = true, re-entering resets to default_scale (2.0).
        config.is_reset_by_restart = true;
        loupe.enter(
            &config,
            LoupeActivation::Toggle,
            VIEWPORT.center(),
            VIEWPORT,
        );
        assert_eq!(loupe.scale(), 2.0);

        // With is_reset_by_page_changed = false, page change keeps loupe active.
        config.is_reset_by_page_changed = false;
        assert!(!loupe.on_page_changed(&config));
        assert!(loupe.is_active());

        // Hiding indicator hides it even while active.
        config.is_visible_loupe_info = false;
        assert!(!loupe.should_show_indicator(&config));

        // Live config narrowing clamps active scale cleanly.
        assert!(loupe.scale_up(&config, 5));
        assert_eq!(loupe.scale(), 7.0);
        config.maximum_scale = 3.5;
        loupe.on_config_changed(&config);
        assert_eq!(loupe.scale(), 3.5);
    }

    #[test]
    fn loupe_transform_requests_finer_pyramid_detail_level_for_high_res_inspection() {
        // A 4000×3200 page fitted into a 1000×800 viewport starts at 0.25x (pyramid level 2).
        let pyramid = Pyramid::new(4000, 3200, TileGrid::new(512, 2));
        let frame = StretchPolicy::default()
            .measure(Rect::from_size(4000.0, 3200.0), None, VIEWPORT, 0.0, 1.0)
            .unwrap();
        let (fitted, _) = frame.place(1.0, 1.0);
        assert!(close(fitted.scale, 0.25));

        let view_for = |f: FittedPage| View {
            source_to_device: Affine::scale(f.scale, f.scale)
                .then(Affine::translate(f.destination.min.x, f.destination.min.y)),
            viewport: f.destination.round_edges().intersect(&VIEWPORT),
        };
        let normal_view = view_for(fitted);
        let normal_level = pyramid.select_level(normal_view.source_per_device(), None, 0.15);
        let normal_plan = plan_frame(
            &pyramid,
            &normal_view,
            normal_level,
            PlanOptions::default(),
            |_| false,
        )
        .unwrap();
        assert_eq!(normal_plan.level, 2);

        // Entering loupe at ×4.0 brings effective scale to 1.0x (full level 0 detail!).
        let config = LoupeConfig {
            default_scale: 4.0,
            ..LoupeConfig::default()
        };
        let mut loupe = LoupeState::new(&config);
        loupe.enter(&config, LoupeActivation::Hold, VIEWPORT.center(), VIEWPORT);
        let loupe_transform = loupe.transform(&config, VIEWPORT, fitted.scale).unwrap();
        let magnified = loupe_transform.apply_to_fitted(fitted);
        assert!(close(magnified.scale, 1.0));

        let loupe_view = view_for(magnified);
        let loupe_level =
            pyramid.select_level(loupe_view.source_per_device(), Some(normal_level), 0.15);
        let loupe_plan = plan_frame(
            &pyramid,
            &loupe_view,
            loupe_level,
            PlanOptions::default(),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            loupe_plan.level, 0,
            "loupe magnification must select crisp level-0 tiles"
        );
        assert!(loupe_plan.wanted.iter().any(|key| key.level == 0));
    }
}
