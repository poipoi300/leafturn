//! The shared effect graph: NeeView 46.3's 14 image effects
//! (`NeeView.Effects.EffectType`), their parameters with bounds and defaults,
//! the ordered layer stack (`ImageEffectConfig`) and named profiles
//! (`EffectProfileCollection`).
//!
//! One graph drives every consumer. [`EffectStack::chain`] resolves the
//! enabled layers into the passes to run, in the order NeeView nests them,
//! and `lt-raster` evaluates that [`EffectChain`] as the deterministic
//! reference while `lt-fx` runs the same passes on the GPU within the
//! tolerance RFC 0178 sets. Display, export and print all start from the
//! same chain, so a profile looks the same wherever it is applied.
//!
//! Parameters keep upstream's names, ranges and defaults (the effect units
//! in `NeeView/NeeView/Effects` and the Blend SDK effects they bind), so a
//! NeeView profile imports as numbers rather than an approximation.

mod colorize;
mod params;
mod profile;
mod stack;

pub use colorize::{ColorizePoint, MAX_POINTS, MAX_STRENGTH, MIN_POINTS, colorize_lut};
pub use params::{Argb, ParamError, ParamKind, ParamSpec, ParamValue, round5};
pub use profile::{
    DEFAULT_PROFILE_ID, EffectCache, EffectProfile, EffectProfiles, MAX_PROFILES, ProfileError,
};
pub use stack::{EffectChain, EffectLayer, EffectStack, MAX_LAYERS, StackError};

use crate::geom::Point;
use params::num;

/// One of NeeView's 14 image effects, in `EffectType`'s order. Upstream's
/// `None` (0) is a layer without an effect, which [`EffectLayer::effect`]
/// spells as `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EffectType {
    /// Input and output levels with a midtone bias.
    Level,
    /// Hue rotation and saturation and brightness scaling.
    Hsv,
    /// Keeps the colours near one hue and greys the rest.
    ColorSelect,
    /// Maps luminance through a gradient of control points.
    Colorize,
    /// WPF's Gaussian blur.
    Blur,
    /// Thresholded brightening with saturation controls.
    Bloom,
    /// Greyscale tinted by a colour.
    Monochrome,
    /// Desaturates and tones between a dark and a light colour.
    ColorTone,
    /// Adds a diagonal difference of neighbours.
    Sharpen,
    /// A grey relief from a diagonal difference of neighbours.
    Embossed,
    /// Bricks of one colour, odd rows offset by half a brick.
    Pixelate,
    /// A lens that magnifies a disc and blends out over a ring.
    Magnify,
    /// Concentric waves with shading.
    Ripple,
    /// Twists the image around a centre.
    Swirl,
}

impl EffectType {
    /// Every effect, in upstream order.
    pub const ALL: [Self; 14] = [
        Self::Level,
        Self::Hsv,
        Self::ColorSelect,
        Self::Colorize,
        Self::Blur,
        Self::Bloom,
        Self::Monochrome,
        Self::ColorTone,
        Self::Sharpen,
        Self::Embossed,
        Self::Pixelate,
        Self::Magnify,
        Self::Ripple,
        Self::Swirl,
    ];

    /// The `EffectType` number upstream stores: 1 to 14.
    #[must_use]
    pub const fn upstream_value(self) -> i32 {
        self as i32 + 1
    }

    /// The effect upstream numbers `value`, or `None` for its `None` (0) and
    /// numbers it does not define.
    #[must_use]
    pub fn from_upstream(value: i64) -> Option<Self> {
        let index = usize::try_from(value.checked_sub(1)?).ok()?;
        Self::ALL.get(index).copied()
    }

    /// Upstream's spelling, which settings files and scripts use.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Level => "Level",
            Self::Hsv => "Hsv",
            Self::ColorSelect => "ColorSelect",
            Self::Colorize => "Colorize",
            Self::Blur => "Blur",
            Self::Bloom => "Bloom",
            Self::Monochrome => "Monochrome",
            Self::ColorTone => "ColorTone",
            Self::Sharpen => "Sharpen",
            Self::Embossed => "Embossed",
            Self::Pixelate => "Pixelate",
            Self::Magnify => "Magnify",
            Self::Ripple => "Ripple",
            Self::Swirl => "Swirl",
        }
    }

    /// The effect upstream spells `name`, case-sensitively.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// The English label of upstream's effect list.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hsv => "HSV",
            Self::ColorSelect => "Color select",
            Self::ColorTone => "Color tone",
            _ => self.name(),
        }
    }

    /// The parity ledger row that tracks the effect.
    #[must_use]
    pub const fn ledger_id(self) -> &'static str {
        match self {
            Self::Level => "effect.Level",
            Self::Hsv => "effect.Hsv",
            Self::ColorSelect => "effect.ColorSelect",
            Self::Colorize => "effect.Colorize",
            Self::Blur => "effect.Blur",
            Self::Bloom => "effect.Bloom",
            Self::Monochrome => "effect.Monochrome",
            Self::ColorTone => "effect.ColorTone",
            Self::Sharpen => "effect.Sharpen",
            Self::Embossed => "effect.Embossed",
            Self::Pixelate => "effect.Pixelate",
            Self::Magnify => "effect.Magnify",
            Self::Ripple => "effect.Ripple",
            Self::Swirl => "effect.Swirl",
        }
    }

    /// The parameters, in upstream's property order.
    #[must_use]
    pub const fn params(self) -> &'static [ParamSpec] {
        match self {
            Self::Level => Level::PARAMS,
            Self::Hsv => Hsv::PARAMS,
            Self::ColorSelect => ColorSelect::PARAMS,
            Self::Colorize => Colorize::PARAMS,
            Self::Blur => Blur::PARAMS,
            Self::Bloom => Bloom::PARAMS,
            Self::Monochrome => Monochrome::PARAMS,
            Self::ColorTone => ColorTone::PARAMS,
            Self::Sharpen => Sharpen::PARAMS,
            Self::Embossed => Embossed::PARAMS,
            Self::Pixelate => Pixelate::PARAMS,
            Self::Magnify => Magnify::PARAMS,
            Self::Ripple => Ripple::PARAMS,
            Self::Swirl => Swirl::PARAMS,
        }
    }

    /// The effect with upstream's defaults.
    #[must_use]
    pub fn default_effect(self) -> Effect {
        match self {
            Self::Level => Effect::Level(Level::default()),
            Self::Hsv => Effect::Hsv(Hsv::default()),
            Self::ColorSelect => Effect::ColorSelect(ColorSelect::default()),
            Self::Colorize => Effect::Colorize(Colorize::default()),
            Self::Blur => Effect::Blur(Blur::default()),
            Self::Bloom => Effect::Bloom(Bloom::default()),
            Self::Monochrome => Effect::Monochrome(Monochrome::default()),
            Self::ColorTone => Effect::ColorTone(ColorTone::default()),
            Self::Sharpen => Effect::Sharpen(Sharpen::default()),
            Self::Embossed => Effect::Embossed(Embossed::default()),
            Self::Pixelate => Effect::Pixelate(Pixelate::default()),
            Self::Magnify => Effect::Magnify(Magnify::default()),
            Self::Ripple => Effect::Ripple(Ripple::default()),
            Self::Swirl => Effect::Swirl(Swirl::default()),
        }
    }
}

/// One effect with its parameters.
#[derive(Clone, Debug, PartialEq)]
#[allow(missing_docs)] // Each variant carries the parameters of its namesake.
pub enum Effect {
    Level(Level),
    Hsv(Hsv),
    ColorSelect(ColorSelect),
    Colorize(Colorize),
    Blur(Blur),
    Bloom(Bloom),
    Monochrome(Monochrome),
    ColorTone(ColorTone),
    Sharpen(Sharpen),
    Embossed(Embossed),
    Pixelate(Pixelate),
    Magnify(Magnify),
    Ripple(Ripple),
    Swirl(Swirl),
}

macro_rules! dispatch {
    ($effect:expr, $inner:ident => $body:expr) => {
        match $effect {
            Effect::Level($inner) => $body,
            Effect::Hsv($inner) => $body,
            Effect::ColorSelect($inner) => $body,
            Effect::Colorize($inner) => $body,
            Effect::Blur($inner) => $body,
            Effect::Bloom($inner) => $body,
            Effect::Monochrome($inner) => $body,
            Effect::ColorTone($inner) => $body,
            Effect::Sharpen($inner) => $body,
            Effect::Embossed($inner) => $body,
            Effect::Pixelate($inner) => $body,
            Effect::Magnify($inner) => $body,
            Effect::Ripple($inner) => $body,
            Effect::Swirl($inner) => $body,
        }
    };
}

impl Effect {
    /// Which effect this is.
    #[must_use]
    pub const fn kind(&self) -> EffectType {
        match self {
            Self::Level(_) => EffectType::Level,
            Self::Hsv(_) => EffectType::Hsv,
            Self::ColorSelect(_) => EffectType::ColorSelect,
            Self::Colorize(_) => EffectType::Colorize,
            Self::Blur(_) => EffectType::Blur,
            Self::Bloom(_) => EffectType::Bloom,
            Self::Monochrome(_) => EffectType::Monochrome,
            Self::ColorTone(_) => EffectType::ColorTone,
            Self::Sharpen(_) => EffectType::Sharpen,
            Self::Embossed(_) => EffectType::Embossed,
            Self::Pixelate(_) => EffectType::Pixelate,
            Self::Magnify(_) => EffectType::Magnify,
            Self::Ripple(_) => EffectType::Ripple,
            Self::Swirl(_) => EffectType::Swirl,
        }
    }

    /// Whether every parameter holds upstream's default.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == self.kind().default_effect()
    }

    /// The value of the parameter upstream names `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<ParamValue> {
        dispatch!(self, inner => inner.get(key))
    }

    /// Stores a value as a settings file holds it: the key must exist, the
    /// value must have its kind and lie within its bounds, and nothing else
    /// changes. On failure the effect is unchanged.
    ///
    /// # Errors
    ///
    /// Names the key and why the value was refused.
    pub fn set(&mut self, key: &str, value: ParamValue) -> Result<(), ParamError> {
        let kind = self.kind();
        let spec = kind
            .params()
            .iter()
            .find(|spec| spec.key == key)
            .ok_or_else(|| ParamError::UnknownKey {
                effect: kind.name(),
                key: key.to_owned(),
            })?;
        spec.check(&value)?;
        dispatch!(self, inner => inner.put(spec.key, value));
        Ok(())
    }

    /// Applies an edit as upstream's property setters do: numbers are
    /// clamped to their bounds and rounded to five decimal places
    /// (`AppMath.Round`), and moving Level's black or white point keeps its
    /// centre at the same relative position. Returns whether anything
    /// changed. A non-finite number, an unknown key or a value of the wrong
    /// kind changes nothing.
    pub fn edit(&mut self, key: &str, value: ParamValue) -> bool {
        let Some(spec) = self.kind().params().iter().find(|spec| spec.key == key) else {
            return false;
        };
        let Some(value) = spec.normalize(value) else {
            return false;
        };
        let before = self.clone();
        if let (Self::Level(level), ParamValue::Number(number)) = (&mut *self, &value)
            && matches!(key, "Black" | "White")
        {
            level.move_point(key == "Black", *number);
        } else {
            dispatch!(self, inner => inner.put(spec.key, value));
        }
        *self != before
    }

    /// Checks every parameter against its bounds.
    ///
    /// # Errors
    ///
    /// The first parameter out of bounds.
    pub fn validate(&self) -> Result<(), ParamError> {
        for spec in self.kind().params() {
            let value = self.get(spec.key).expect("every declared key is readable");
            spec.check(&value)?;
        }
        Ok(())
    }

    /// The effect with every parameter forced into its bounds: a number is
    /// clamped and a non-finite one takes its default, and Colorize keeps
    /// between two and ten control points. Renderers evaluate this, so no
    /// value can reach their maths outside the contract.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let defaults = self.kind().default_effect();
        let mut clean = self.clone();
        for spec in self.kind().params() {
            let value = self.get(spec.key).expect("every declared key is readable");
            let fallback = defaults.get(spec.key).expect("defaults declare every key");
            let fixed = spec.coerce(value, fallback);
            dispatch!(&mut clean, inner => inner.put(spec.key, fixed));
        }
        clean
    }
}

params::effect_params! {
    /// `LevelEffectUnit`: input levels, a midtone bias and output levels.
    Level {
        /// Input black point, 0 to 1. Default 0.
        black: f64 => "Black", "Black", num(0.0, 1.0, 0.01), 0.0;
        /// Input white point, 0 to 1. Default 1.
        white: f64 => "White", "White", num(0.0, 1.0, 0.01), 1.0;
        /// Where the midtone falls between the points, 0 to 1. Default 0.5.
        center: f64 => "Center", "Center", num(0.0, 1.0, 0.01), 0.5;
        /// Output black, 0 to 1. Default 0.
        minimum: f64 => "Minimum", "Min", num(0.0, 1.0, 0.01), 0.0;
        /// Output white, 0 to 1. Default 1.
        maximum: f64 => "Maximum", "Max", num(0.0, 1.0, 0.01), 1.0;
    }
}

impl Level {
    /// `LevelEffectUnit.Black` and `White`: moving a point keeps the centre
    /// at the same fraction of the way between them, or halfway when the
    /// points coincide.
    fn move_point(&mut self, black: bool, value: f64) {
        let span = self.white - self.black;
        let rate = if span == 0.0 {
            0.5
        } else {
            (self.center - self.black) / span
        };
        let point = if black {
            &mut self.black
        } else {
            &mut self.white
        };
        if *point == value {
            return;
        }
        *point = value;
        self.center = round5((self.black + rate * (self.white - self.black)).clamp(0.0, 1.0));
    }
}

params::effect_params! {
    /// `HsvEffectUnit`: hue rotation and saturation and brightness scaling.
    Hsv {
        /// Hue rotation in degrees, 0 to 360. Default 0.
        hue: f64 => "Hue", "Hue", num(0.0, 360.0, 1.0), 0.0;
        /// Saturation towards grey (negative) or full (positive), -1 to 1.
        saturation: f64 => "Saturation", "Saturation", num(-1.0, 1.0, 0.01), 0.0;
        /// Brightness towards black (negative) or white (positive), -1 to 1.
        value: f64 => "Value", "Brightness", num(-1.0, 1.0, 0.01), 0.0;
    }
}

params::effect_params! {
    /// `ColorSelectEffectUnit`: keeps colours near a hue, greys the rest.
    ColorSelect {
        /// The hue kept, in degrees, 0 to 360. Default 15.
        hue: f64 => "Hue", "Hue", num(0.0, 360.0, 1.0), 15.0;
        /// Width of the kept band as a fraction of the hue circle, 0 to 1.
        range: f64 => "Range", "Range", num(0.0, 1.0, 0.01), 0.1;
        /// Width of the fade outside the band, 0 to 0.2. Default 0.1.
        curve: f64 => "Curve", "Curve", num(0.0, 0.2, 0.005), 0.1;
    }
}

params::effect_params! {
    /// `ColorizeEffectUnit`: luminance mapped through a gradient.
    Colorize {
        /// Two to ten control points, darkest first.
        points: Vec<ColorizePoint> => "Points", "Control points", ParamKind::Points, colorize::default_points();
        /// How far the mapped colour keeps the source luminance, 0 to 1.
        luminance_weight: f64 => "LuminanceWeight", "Luminance weight", num(0.0, 1.0, 0.01), 1.0;
    }
}

impl Colorize {
    /// The 256-entry gradient upstream's `ColorizeEffectTools.CreateLutBrush`
    /// bakes, as straight RGBA bytes, or `None` with fewer than two points.
    #[must_use]
    pub fn lut(&self) -> Option<[[u8; 4]; 256]> {
        colorize_lut(&self.points)
    }
}

params::effect_params! {
    /// `BlurEffectUnit`: WPF's Gaussian `BlurEffect`.
    Blur {
        /// Radius in logical pixels, 0 to 100. Default 5.
        radius: f64 => "Radius", "Radius", num(0.0, 100.0, 1.0), 5.0;
    }
}

params::effect_params! {
    /// `BloomEffectUnit`: the Blend SDK's single-pass bloom.
    Bloom {
        /// Scale of the base image, 0 to 4. Default 1.
        base_intensity: f64 => "BaseIntensity", "Base intensity", num(0.0, 4.0, 0.05), 1.0;
        /// Saturation of the base image, 0 to 4. Default 1.
        base_saturation: f64 => "BaseSaturation", "Base saturation", num(0.0, 4.0, 0.05), 1.0;
        /// Scale of the bloom, 0 to 4. Default 1.25.
        bloom_intensity: f64 => "BloomIntensity", "Bloom intensity", num(0.0, 4.0, 0.05), 1.25;
        /// Saturation of the bloom, 0 to 4. Default 1.
        bloom_saturation: f64 => "BloomSaturation", "Bloom saturation", num(0.0, 4.0, 0.05), 1.0;
        /// Brightness where the bloom starts, 0 to 1. Default 0.25.
        threshold: f64 => "Threshold", "Threshold", num(0.0, 1.0, 0.01), 0.25;
    }
}

params::effect_params! {
    /// `MonochromeEffectUnit`: greyscale times a colour.
    Monochrome {
        /// The tint, whose alpha scales the image's. Default opaque white.
        color: Argb => "Color", "Color", ParamKind::Color, Argb::new(0xFF, 0xFF, 0xFF, 0xFF);
    }
}

params::effect_params! {
    /// `ColorToneEffectUnit`: desaturates and tones between two colours.
    ColorTone {
        /// The colour of the shadows. Default `#FF338000`.
        dark_color: Argb => "DarkColor", "Dark color", ParamKind::Color, Argb::new(0xFF, 0x33, 0x80, 0x00);
        /// The colour of the highlights. Default `#FFFFE580`.
        light_color: Argb => "LightColor", "Light color", ParamKind::Color, Argb::new(0xFF, 0xFF, 0xE5, 0x80);
        /// How far towards the two-colour tone, 0 to 1. Default 0.5.
        tone_amount: f64 => "ToneAmount", "Tone amount", num(0.0, 1.0, 0.01), 0.5;
        /// How far towards grey, 0 to 1. Default 0.5.
        desaturation: f64 => "Desaturation", "Desaturation", num(0.0, 1.0, 0.01), 0.5;
    }
}

params::effect_params! {
    /// `SharpenEffectUnit`: adds a diagonal neighbour difference.
    Sharpen {
        /// Strength, 0 to 4. Default 2.
        amount: f64 => "Amount", "Amount", num(0.0, 4.0, 0.05), 2.0;
        /// Neighbour offset in thousandths of the image, 0 to 2. Default 0.5.
        height: f64 => "Height", "Height", num(0.0, 2.0, 0.05), 0.5;
    }
}

params::effect_params! {
    /// `EmbossedEffectUnit`: a relief from a diagonal neighbour difference.
    Embossed {
        /// The relief's base colour. Default `#FF808080`.
        color: Argb => "Color", "Color", ParamKind::Color, Argb::new(0xFF, 0x80, 0x80, 0x80);
        /// Strength, -5 to 5. Default 3.
        amount: f64 => "Amount", "Amount", num(-5.0, 5.0, 0.1), 3.0;
        /// Neighbour offset in thousandths of the image, 0 to 5. Default 1.
        height: f64 => "Height", "Height", num(0.0, 5.0, 0.1), 1.0;
    }
}

params::effect_params! {
    /// `PixelateEffectUnit`: bricks of one colour.
    Pixelate {
        /// Coarseness, 0 to 1: bricks are `1 / (1 - p)` pixels along the
        /// image's longer side. Default 0.75.
        pixelation: f64 => "Pixelation", "Pixelation", num(0.0, 1.0, 0.01), 0.75;
    }
}

params::effect_params! {
    /// `MagnifyEffectUnit`: a lens over a disc, blending out over a ring.
    Magnify {
        /// Lens centre in image fractions. Default the middle.
        center: Point => "Center", "Center", ParamKind::Point, Point::new(0.5, 0.5);
        /// Magnification: the disc shows `1 - amount` of its size, 0 to 1.
        amount: f64 => "Amount", "Amount", num(0.0, 1.0, 0.01), 0.5;
        /// Radius of the magnified disc in image fractions, 0 to 1.
        inner_radius: f64 => "InnerRadius", "Inner radius", num(0.0, 1.0, 0.01), 0.2;
        /// Radius where the lens ends, 0 to 1. Default 0.4.
        outer_radius: f64 => "OuterRadius", "Outer radius", num(0.0, 1.0, 0.01), 0.4;
    }
}

params::effect_params! {
    /// `RippleEffectUnit`: concentric waves.
    Ripple {
        /// Wave centre in image fractions. Default the middle.
        center: Point => "Center", "Center", ParamKind::Point, Point::new(0.5, 0.5);
        /// Waves per unit of distance, in radians, 0 to 100. Default 40.
        frequency: f64 => "Frequency", "Frequency", num(0.0, 100.0, 1.0), 40.0;
        /// Displacement in image fractions, 0 to 1. Default 0.1.
        magnitude: f64 => "Magnitude", "Magnitude", num(0.0, 1.0, 0.01), 0.1;
        /// Phase in radians, 0 to 100. Default 10.
        phase: f64 => "Phase", "Phase", num(0.0, 100.0, 1.0), 10.0;
    }
}

params::effect_params! {
    /// `SwirlEffectUnit`: twists the image around a centre.
    Swirl {
        /// Twist centre in image fractions. Default the middle.
        center: Point => "Center", "Center", ParamKind::Point, Point::new(0.5, 0.5);
        /// Radians of twist per unit of distance, -50 to 50. Default 10.
        twist_amount: f64 => "TwistAmount", "Twist amount", num(-50.0, 50.0, 1.0), 10.0;
    }
}

#[cfg(test)]
mod tests;
