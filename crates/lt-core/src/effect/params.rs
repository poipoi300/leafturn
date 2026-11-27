//! Parameter values, their descriptors and bounds, and the macro that gives
//! each effect its typed fields and generic access by upstream key.

use std::fmt;

use super::ColorizePoint;
use super::colorize::{MAX_POINTS, MAX_STRENGTH, MIN_POINTS};
use crate::geom::Point;

/// A colour as WPF's `System.Windows.Media.Color` stores it: straight
/// (not premultiplied) 8-bit sRGB channels with alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Argb {
    /// Alpha, 255 opaque.
    pub a: u8,
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Argb {
    /// A colour from its channels.
    #[must_use]
    pub const fn new(a: u8, r: u8, g: u8, b: u8) -> Self {
        Self { a, r, g, b }
    }

    /// Reads `#AARRGGBB`, the form upstream's settings write, or `#RRGGBB`
    /// for an opaque colour. Hex digits may be either case.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#')?;
        if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
        match digits.len() {
            8 => Some(Self::new(byte(0)?, byte(2)?, byte(4)?, byte(6)?)),
            6 => Some(Self::new(0xFF, byte(0)?, byte(2)?, byte(4)?)),
            _ => None,
        }
    }

    /// `#AARRGGBB` in upper case, as `Color.ToString` writes it.
    #[must_use]
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}{:02X}", self.a, self.r, self.g, self.b)
    }

    /// The colour as a shader constant, `[r, g, b, a]` each divided by 255:
    /// straight and sRGB-encoded, as WPF's `ConvertValueToMilColorF` passes
    /// a `Color` to a pixel shader.
    #[must_use]
    pub fn unit(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a].map(|channel| f32::from(channel) / 255.0)
    }
}

impl fmt::Display for Argb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Rounds to five decimal places, ties to even, as upstream's
/// `AppMath.Round` rounds every edited effect parameter.
#[must_use]
pub fn round5(value: f64) -> f64 {
    (value * 1e5).round_ties_even() / 1e5
}

/// How a parameter is edited and bounded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParamKind {
    /// A number within `min..=max`, edited in `step`s. The bounds are
    /// upstream's `PropertyRange`; the step is Leafturn's.
    Number {
        /// Lowest value.
        min: f64,
        /// Highest value.
        max: f64,
        /// The increment an editor offers.
        step: f64,
    },
    /// An `#AARRGGBB` colour.
    Color,
    /// A point in image fractions, each coordinate from 0 to 1.
    Point,
    /// Colorize's two to ten control points.
    Points,
}

pub(crate) const fn num(min: f64, max: f64, step: f64) -> ParamKind {
    ParamKind::Number { min, max, step }
}

/// One parameter of an effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamSpec {
    /// Upstream's property name, which settings files use.
    pub key: &'static str,
    /// Upstream's English label.
    pub label: &'static str,
    /// Its kind and bounds.
    pub kind: ParamKind,
}

/// A parameter value.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamValue {
    /// A number.
    Number(f64),
    /// A colour.
    Color(Argb),
    /// A point in image fractions.
    Point(Point),
    /// Colorize's control points.
    Points(Vec<ColorizePoint>),
}

/// Why a parameter value was refused.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamError {
    /// The effect has no parameter of that name.
    UnknownKey {
        /// The effect's upstream name.
        effect: &'static str,
        /// The key asked for.
        key: String,
    },
    /// The value is not of the parameter's kind.
    WrongKind {
        /// The parameter.
        key: &'static str,
    },
    /// A number or coordinate is not finite or lies outside its bounds.
    OutOfRange {
        /// The parameter.
        key: &'static str,
        /// Lowest value allowed.
        min: f64,
        /// Highest value allowed.
        max: f64,
    },
    /// Colorize needs two to ten control points.
    PointCount {
        /// How many there were.
        count: usize,
    },
}

impl fmt::Display for ParamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey { effect, key } => write!(f, "{effect} has no parameter {key}"),
            Self::WrongKind { key } => write!(f, "{key} has the wrong kind of value"),
            Self::OutOfRange { key, min, max } => {
                write!(f, "{key} must be a number from {min} to {max}")
            }
            Self::PointCount { count } => write!(
                f,
                "Points needs {MIN_POINTS} to {MAX_POINTS} control points, not {count}"
            ),
        }
    }
}

impl std::error::Error for ParamError {}

impl ParamSpec {
    /// Accepts `value` only when it has this parameter's kind and bounds.
    pub(crate) fn check(&self, value: &ParamValue) -> Result<(), ParamError> {
        let range = |min: f64, max: f64, number: f64| {
            (min..=max)
                .contains(&number)
                .then_some(())
                .ok_or(ParamError::OutOfRange {
                    key: self.key,
                    min,
                    max,
                })
        };
        match (self.kind, value) {
            (ParamKind::Number { min, max, .. }, ParamValue::Number(number)) => {
                range(min, max, *number)
            }
            (ParamKind::Color, ParamValue::Color(_)) => Ok(()),
            (ParamKind::Point, ParamValue::Point(point)) => {
                range(0.0, 1.0, point.x)?;
                range(0.0, 1.0, point.y)
            }
            (ParamKind::Points, ParamValue::Points(points)) => {
                if !(MIN_POINTS..=MAX_POINTS).contains(&points.len()) {
                    return Err(ParamError::PointCount {
                        count: points.len(),
                    });
                }
                points
                    .iter()
                    .try_for_each(|point| range(0.0, MAX_STRENGTH, point.strength))
            }
            _ => Err(ParamError::WrongKind { key: self.key }),
        }
    }

    /// The value an editor stores: numbers and coordinates clamped and
    /// rounded to five places, or `None` for a non-finite number, a value of
    /// the wrong kind or a control-point list of the wrong length.
    pub(crate) fn normalize(&self, value: ParamValue) -> Option<ParamValue> {
        let fit = |min: f64, max: f64, number: f64| {
            number.is_finite().then(|| round5(number.clamp(min, max)))
        };
        match (self.kind, value) {
            (ParamKind::Number { min, max, .. }, ParamValue::Number(number)) => {
                fit(min, max, number).map(ParamValue::Number)
            }
            (ParamKind::Color, color @ ParamValue::Color(_)) => Some(color),
            (ParamKind::Point, ParamValue::Point(point)) => Some(ParamValue::Point(Point::new(
                fit(0.0, 1.0, point.x)?,
                fit(0.0, 1.0, point.y)?,
            ))),
            (ParamKind::Points, ParamValue::Points(points)) => {
                if !(MIN_POINTS..=MAX_POINTS).contains(&points.len()) {
                    return None;
                }
                points
                    .into_iter()
                    .map(|point| {
                        Some(ColorizePoint {
                            strength: fit(0.0, MAX_STRENGTH, point.strength)?,
                            ..point
                        })
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(ParamValue::Points)
            }
            _ => None,
        }
    }

    /// `value` forced into bounds for evaluation: a non-finite number or
    /// coordinate takes the matching part of `fallback`, and a control-point
    /// list keeps at most ten points or falls back when it has fewer than
    /// two.
    pub(crate) fn coerce(&self, value: ParamValue, fallback: ParamValue) -> ParamValue {
        let fit = |min: f64, max: f64, number: f64, default: f64| {
            if number.is_finite() {
                number.clamp(min, max)
            } else {
                default
            }
        };
        match (self.kind, value, fallback) {
            (
                ParamKind::Number { min, max, .. },
                ParamValue::Number(number),
                ParamValue::Number(default),
            ) => ParamValue::Number(fit(min, max, number, default)),
            (ParamKind::Point, ParamValue::Point(point), ParamValue::Point(default)) => {
                ParamValue::Point(Point::new(
                    fit(0.0, 1.0, point.x, default.x),
                    fit(0.0, 1.0, point.y, default.y),
                ))
            }
            (ParamKind::Points, ParamValue::Points(points), fallback)
                if points.len() < MIN_POINTS =>
            {
                fallback
            }
            (ParamKind::Points, ParamValue::Points(points), _) => ParamValue::Points(
                points
                    .into_iter()
                    .take(MAX_POINTS)
                    .map(|point| ColorizePoint {
                        strength: fit(0.0, MAX_STRENGTH, point.strength, 1.0),
                        ..point
                    })
                    .collect(),
            ),
            (_, value, _) => value,
        }
    }
}

/// A Rust type that holds one kind of parameter value.
pub(crate) trait Param: Sized {
    fn to_value(&self) -> ParamValue;
    fn from_value(value: ParamValue) -> Option<Self>;
}

impl Param for f64 {
    fn to_value(&self) -> ParamValue {
        ParamValue::Number(*self)
    }
    fn from_value(value: ParamValue) -> Option<Self> {
        if let ParamValue::Number(number) = value {
            Some(number)
        } else {
            None
        }
    }
}

impl Param for Argb {
    fn to_value(&self) -> ParamValue {
        ParamValue::Color(*self)
    }
    fn from_value(value: ParamValue) -> Option<Self> {
        if let ParamValue::Color(color) = value {
            Some(color)
        } else {
            None
        }
    }
}

impl Param for Point {
    fn to_value(&self) -> ParamValue {
        ParamValue::Point(*self)
    }
    fn from_value(value: ParamValue) -> Option<Self> {
        if let ParamValue::Point(point) = value {
            Some(point)
        } else {
            None
        }
    }
}

impl Param for Vec<ColorizePoint> {
    fn to_value(&self) -> ParamValue {
        ParamValue::Points(self.clone())
    }
    fn from_value(value: ParamValue) -> Option<Self> {
        if let ParamValue::Points(points) = value {
            Some(points)
        } else {
            None
        }
    }
}

/// Declares an effect's parameter struct, its defaults, its descriptors and
/// generic access by upstream key, from one list of fields.
macro_rules! effect_params {
    (
        $(#[$meta:meta])*
        $name:ident {
            $(
                $(#[$field_meta:meta])*
                $field:ident: $ty:ty => $key:literal, $label:literal, $kind:expr, $default:expr;
            )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq)]
        pub struct $name {
            $($(#[$field_meta])* pub $field: $ty,)+
        }

        impl Default for $name {
            fn default() -> Self {
                Self { $($field: $default,)+ }
            }
        }

        impl $name {
            /// The parameters, in upstream's property order.
            pub const PARAMS: &'static [$crate::effect::ParamSpec] = &[
                $($crate::effect::ParamSpec { key: $key, label: $label, kind: $kind },)+
            ];

            fn get(&self, key: &str) -> Option<$crate::effect::ParamValue> {
                match key {
                    $($key => Some($crate::effect::params::Param::to_value(&self.$field)),)+
                    _ => None,
                }
            }

            /// Stores a value already checked against the key's kind.
            fn put(&mut self, key: &str, value: $crate::effect::ParamValue) {
                $(
                    if key == $key {
                        self.$field = $crate::effect::params::Param::from_value(value)
                            .expect("the value was checked against its kind");
                        return;
                    }
                )+
            }
        }
    };
}

pub(crate) use effect_params;
