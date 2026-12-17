//! The reading state one callback reads, and the effects it proposes.
//!
//! The coordinator builds a [`Snapshot`] before each callback. The script
//! reads it through `nv` and never sees live reader state, so nothing it
//! reads moves while it runs. Member names follow NeeView 46.3's
//! `BookAccessor`, `PageAccessor` and `ViewPageAccessor` (MIT, commit
//! 686a433).

use std::collections::BTreeMap;
use std::sync::Arc;

use lt_command::Invocation;

use crate::Trigger;

/// A value a script reads or writes through the facade.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "worker", derive(serde::Serialize, serde::Deserialize))]
pub enum Scalar {
    /// A Luau boolean.
    Bool(bool),
    /// A finite Luau number.
    Number(f64),
    /// A Luau number with no fractional part, for an integer setting.
    Integer(i64),
    /// A Luau string; also an enumeration member's name.
    Text(String),
}

/// Powers of ten `10^0..=10^15`, each exact in IEEE-754 `f64`.
const POWERS_OF_TEN: [f64; 16] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];

/// Above `2^52`, a scaled IEEE-754 `f64` already has `ulp >= 1.0`, so
/// `round_ties_even()` is a no-op and multiplying/dividing by `10^d` would only
/// perturb exact values or overflow.
const SCALED_ROUND_LIMIT: f64 = 4_503_599_627_370_496.0;

/// Why a numeric setting's write normalisation rule is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    /// A real-number bound was NaN or infinite.
    #[error("setting bound must be finite")]
    NonFiniteBound,
    /// The lower bound was greater than the upper bound.
    #[error("setting lower bound exceeds upper bound")]
    InvertedBounds,
    /// The requested decimal precision exceeds `.NET`'s `double.Round` range (`0..=15`).
    #[error(
        "rounding precision {0} exceeds maximum of {max} decimal places",
        max = NumberRule::MAX_DECIMAL_PLACES
    )]
    PrecisionOutOfRange(u8),
}

/// Normalisation a real-number setting's setter applies on write.
///
/// Matches NeeView 46.3's config setters (`AppMath.Round`, `Math.Max`,
/// `MathUtility.Clamp`): finite writes are clamped to `[min, max]` first and
/// then rounded half-to-even to `decimal_places` decimal digits.
///
/// Because clamping runs before rounding (matching `AppMath.Round(Math.Max(...))`),
/// a rule is idempotent for every valid combination of bounds and precision; if a
/// caller supplies a bound with more precision than `decimal_places`, a clamped
/// result rounds to the nearest multiple of `10^-decimal_places`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "worker", derive(serde::Serialize))]
pub struct NumberRule {
    min: Option<f64>,
    max: Option<f64>,
    decimal_places: Option<u8>,
}

impl NumberRule {
    /// No bounds and no decimal rounding.
    pub const NONE: Self = Self {
        min: None,
        max: None,
        decimal_places: None,
    };

    /// Maximum decimal places accepted for rounding, matching `.NET`'s
    /// `double.Round(double, int)` (`0..=15`).
    pub const MAX_DECIMAL_PLACES: u8 = 15;

    /// Decimal places NeeView's `AppMath.Round` keeps by default.
    pub const NEEVIEW_DECIMAL_PLACES: u8 = 5;

    /// NeeView's default `AppMath.Round(value)` rule: five decimal places, unbounded.
    pub const NEEVIEW_ROUND: Self = Self {
        min: None,
        max: None,
        decimal_places: Some(Self::NEEVIEW_DECIMAL_PLACES),
    };

    /// Builds a validated normalisation rule for a real-number setting.
    pub const fn new(
        min: Option<f64>,
        max: Option<f64>,
        decimal_places: Option<u8>,
    ) -> Result<Self, RuleError> {
        let min = match min {
            Some(bound) if !bound.is_finite() => return Err(RuleError::NonFiniteBound),
            Some(0.0) => Some(0.0),
            other => other,
        };
        let max = match max {
            Some(bound) if !bound.is_finite() => return Err(RuleError::NonFiniteBound),
            Some(0.0) => Some(0.0),
            other => other,
        };
        if let (Some(low), Some(high)) = (min, max)
            && low > high
        {
            return Err(RuleError::InvertedBounds);
        }
        if let Some(digits) = decimal_places
            && digits > Self::MAX_DECIMAL_PLACES
        {
            return Err(RuleError::PrecisionOutOfRange(digits));
        }
        Ok(Self {
            min,
            max,
            decimal_places,
        })
    }

    /// Sets the lower bound while keeping any upper bound and rounding precision.
    pub const fn with_min(self, min: f64) -> Result<Self, RuleError> {
        Self::new(Some(min), self.max, self.decimal_places)
    }

    /// Sets the upper bound while keeping any lower bound and rounding precision.
    pub const fn with_max(self, max: f64) -> Result<Self, RuleError> {
        Self::new(self.min, Some(max), self.decimal_places)
    }

    /// Sets both lower and upper bounds while keeping any rounding precision.
    pub const fn with_bounds(self, min: f64, max: f64) -> Result<Self, RuleError> {
        Self::new(Some(min), Some(max), self.decimal_places)
    }

    /// Sets the decimal rounding precision while keeping any bounds.
    pub const fn with_decimal_places(self, digits: u8) -> Result<Self, RuleError> {
        Self::new(self.min, self.max, Some(digits))
    }

    /// The inclusive lower bound, if any.
    pub const fn min(self) -> Option<f64> {
        self.min
    }

    /// The inclusive upper bound, if any.
    pub const fn max(self) -> Option<f64> {
        self.max
    }

    /// The decimal rounding precision, if any.
    pub const fn decimal_places(self) -> Option<u8> {
        self.decimal_places
    }

    /// Applies the rule to a finite value, returning `None` for NaN or infinity.
    ///
    /// Clamps to `[min, max]`, then rounds half-to-even to `decimal_places`,
    /// and canonicalises `-0.0` to `+0.0`.
    pub fn apply(self, mut value: f64) -> Option<f64> {
        if !value.is_finite() {
            return None;
        }
        if let Some(min) = self.min
            && value < min
        {
            value = min;
        }
        if let Some(max) = self.max
            && value > max
        {
            value = max;
        }
        if let Some(digits) = self.decimal_places {
            let scale = POWERS_OF_TEN[usize::from(digits)];
            let scaled = value * scale;
            if scaled.abs() < SCALED_ROUND_LIMIT {
                value = scaled.round_ties_even() / scale;
            }
        }
        if value == 0.0 {
            value = 0.0;
        }
        Some(value)
    }
}

#[cfg(feature = "worker")]
fn required_option<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    <Option<T> as serde::Deserialize>::deserialize(deserializer)
}

#[cfg(feature = "worker")]
impl<'de> serde::Deserialize<'de> for NumberRule {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawNumberRule {
            #[serde(deserialize_with = "required_option")]
            min: Option<f64>,
            #[serde(deserialize_with = "required_option")]
            max: Option<f64>,
            #[serde(deserialize_with = "required_option")]
            decimal_places: Option<u8>,
        }
        let raw = RawNumberRule::deserialize(deserializer)?;
        Self::new(raw.min, raw.max, raw.decimal_places).map_err(serde::de::Error::custom)
    }
}

/// Normalisation a whole-number setting's setter applies on write.
///
/// Matches NeeView 46.3's integer config setters (`Math.Max`, `Math.Min`,
/// `MathUtility.Clamp`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "worker", derive(serde::Serialize))]
pub struct IntegerRule {
    min: Option<i64>,
    max: Option<i64>,
}

impl IntegerRule {
    /// No bounds.
    pub const NONE: Self = Self {
        min: None,
        max: None,
    };

    /// Builds a validated clamping rule for a whole-number setting.
    pub const fn new(min: Option<i64>, max: Option<i64>) -> Result<Self, RuleError> {
        if let (Some(low), Some(high)) = (min, max)
            && low > high
        {
            return Err(RuleError::InvertedBounds);
        }
        Ok(Self { min, max })
    }

    /// Sets the lower bound while keeping any upper bound.
    pub const fn with_min(self, min: i64) -> Result<Self, RuleError> {
        Self::new(Some(min), self.max)
    }

    /// Sets the upper bound while keeping any lower bound.
    pub const fn with_max(self, max: i64) -> Result<Self, RuleError> {
        Self::new(self.min, Some(max))
    }

    /// Sets both lower and upper bounds.
    pub const fn with_bounds(self, min: i64, max: i64) -> Result<Self, RuleError> {
        Self::new(Some(min), Some(max))
    }

    /// The inclusive lower bound, if any.
    pub const fn min(self) -> Option<i64> {
        self.min
    }

    /// The inclusive upper bound, if any.
    pub const fn max(self) -> Option<i64> {
        self.max
    }

    /// Clamps `value` to `[min, max]`.
    pub const fn apply(self, mut value: i64) -> i64 {
        if let Some(min) = self.min
            && value < min
        {
            value = min;
        }
        if let Some(max) = self.max
            && value > max
        {
            value = max;
        }
        value
    }
}

#[cfg(feature = "worker")]
impl<'de> serde::Deserialize<'de> for IntegerRule {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawIntegerRule {
            #[serde(deserialize_with = "required_option")]
            min: Option<i64>,
            #[serde(deserialize_with = "required_option")]
            max: Option<i64>,
        }
        let raw = RawIntegerRule::deserialize(deserializer)?;
        Self::new(raw.min, raw.max).map_err(serde::de::Error::custom)
    }
}

/// One setting and the values a script may give it. The variant is the
/// setting's type, so a value cannot disagree with it.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "worker", derive(serde::Serialize))]
pub enum Setting {
    /// A switch.
    Bool(bool),
    /// A real number, with any normalisation its setter applies on write.
    Number {
        /// The current value in the snapshot.
        value: f64,
        /// Rounding and bounds applied when a script writes this setting.
        rule: NumberRule,
    },
    /// A whole number, with any clamping its setter applies on write.
    Integer {
        /// The current value in the snapshot.
        value: i64,
        /// Bounds applied when a script writes this setting.
        rule: IntegerRule,
    },
    /// Free text.
    Text(String),
    /// One member of an enumeration, by name.
    Enum {
        /// The current member.
        value: &'static str,
        /// Every member, spelled as NeeView writes them.
        members: &'static [&'static str],
    },
}

impl Setting {
    /// A real-number setting with no write normalisation.
    pub const fn number(value: f64) -> Self {
        Self::Number {
            value,
            rule: NumberRule::NONE,
        }
    }

    /// A real-number setting with write normalisation.
    pub const fn number_with(value: f64, rule: NumberRule) -> Self {
        Self::Number { value, rule }
    }

    /// A whole-number setting with no write normalisation.
    pub const fn integer(value: i64) -> Self {
        Self::Integer {
            value,
            rule: IntegerRule::NONE,
        }
    }

    /// A whole-number setting with write clamping.
    pub const fn integer_with(value: i64, rule: IntegerRule) -> Self {
        Self::Integer { value, rule }
    }

    /// The current value as a script reads it.
    pub fn value(&self) -> Scalar {
        match self {
            Self::Bool(value) => Scalar::Bool(*value),
            Self::Number { value, .. } => Scalar::Number(*value),
            Self::Integer { value, .. } => Scalar::Integer(*value),
            Self::Text(text) => Scalar::Text(text.clone()),
            Self::Enum { value, .. } => Scalar::Text((*value).to_owned()),
        }
    }
}

#[cfg(feature = "worker")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum OwnedSetting {
    Bool(bool),
    Number { value: f64, rule: NumberRule },
    Integer { value: i64, rule: IntegerRule },
    Text(String),
    Enum { value: String, members: Vec<String> },
}

#[cfg(feature = "worker")]
impl OwnedSetting {
    pub(crate) fn value(&self) -> Scalar {
        match self {
            Self::Bool(value) => Scalar::Bool(*value),
            Self::Number { value, .. } => Scalar::Number(*value),
            Self::Integer { value, .. } => Scalar::Integer(*value),
            Self::Text(value) | Self::Enum { value, .. } => Scalar::Text(value.clone()),
        }
    }
}

/// The settings a script reads under `nv.Config`, keyed by dotted path such
/// as `BookSetting.BaseScale`. A path's leading segments are its sections.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config(pub(crate) BTreeMap<String, Setting>);

impl Config {
    /// The setting at `path`, if there is one.
    pub fn get(&self, path: &str) -> Option<&Setting> {
        self.0.get(path)
    }

    /// Whether some setting lies under `path`.
    pub fn is_section(&self, path: &str) -> bool {
        is_section(&self.0, path)
    }
}

impl FromIterator<(String, Setting)> for Config {
    fn from_iter<I: IntoIterator<Item = (String, Setting)>>(settings: I) -> Self {
        Self(settings.into_iter().collect())
    }
}

pub(crate) fn is_section<T>(settings: &BTreeMap<String, T>, path: &str) -> bool {
    let prefix = format!("{path}.");
    settings
        .range(prefix.clone()..)
        .next()
        .is_some_and(|(key, _)| key.starts_with(&prefix))
}

/// One page of the open book.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "worker", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "worker", serde(deny_unknown_fields))]
pub struct Page {
    /// Zero-based position in the book's current order, as upstream's `Index`.
    pub index: usize,
    /// The page's path; inside an archive, the archive path and the entry.
    pub path: String,
    /// The entry's full name within its archive or folder.
    pub raw_path: String,
    /// Size in bytes.
    pub size: u64,
    /// The page is itself a book, such as an archive inside an archive.
    pub is_book: bool,
}

/// A page on screen.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "worker", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "worker", serde(deny_unknown_fields))]
pub struct ViewPage {
    /// The page shown.
    pub page: Page,
    /// The content's width in pixels before scaling.
    pub width: f64,
    /// The content's height in pixels before scaling.
    pub height: f64,
}

/// The open book.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "worker", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "worker", serde(deny_unknown_fields))]
pub struct Book {
    /// The book's path.
    pub path: String,
    /// The book is a video file.
    pub is_media: bool,
    /// The book has no reading history.
    pub is_new: bool,
    /// The book is bookmarked.
    pub is_bookmarked: bool,
    /// Every page in the current order. Shared, because it rarely changes
    /// between callbacks.
    pub pages: Arc<[Page]>,
    /// The pages on screen, in display order.
    pub view_pages: Vec<ViewPage>,
}

/// The state one callback reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// The open book, if any. Without one, `nv.Book.Path` is nil and the
    /// page lists are empty, as upstream.
    pub book: Option<Book>,
    /// Settings scripts may read and, with the `config` grant, change.
    pub config: Arc<Config>,
}

/// One effect of a finished script, in the order the script proposed it.
#[derive(Clone, Debug, PartialEq)]
pub enum Operation {
    /// Change one setting.
    SetConfig {
        /// The setting's dotted path.
        path: String,
        /// The value, checked against the setting's type.
        value: Scalar,
    },
    /// Run a registered command.
    Execute(Invocation),
    /// Show an on-screen message.
    Message(String),
    /// Show a toast notification.
    Toast(String),
}

impl Operation {
    pub(crate) fn text_bytes(&self) -> usize {
        match self {
            Self::SetConfig {
                value: Scalar::Text(text),
                ..
            }
            | Self::Message(text)
            | Self::Toast(text) => text.len(),
            Self::SetConfig { .. } | Self::Execute(_) => 0,
        }
    }
}

/// The ordered effects of one finished run, applied as a unit.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    /// What started the run.
    pub trigger: Trigger,
    /// Effects in proposal order.
    pub operations: Vec<Operation>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_rule_validates_bounds_and_precision() {
        assert_eq!(NumberRule::default(), NumberRule::NONE);
        assert_eq!(
            NumberRule::NEEVIEW_ROUND.decimal_places(),
            Some(NumberRule::NEEVIEW_DECIMAL_PLACES)
        );
        assert_eq!(NumberRule::NEEVIEW_ROUND.min(), None);
        assert_eq!(NumberRule::NEEVIEW_ROUND.max(), None);

        let rule = NumberRule::NONE
            .with_min(-0.0)
            .unwrap()
            .with_max(10.0)
            .unwrap()
            .with_decimal_places(5)
            .unwrap();
        assert_eq!(rule.min().unwrap().to_bits(), 0.0_f64.to_bits());
        assert_eq!(rule.max(), Some(10.0));
        assert_eq!(rule.decimal_places(), Some(5));

        let bounded = NumberRule::NEEVIEW_ROUND.with_bounds(0.1, 30.0).unwrap();
        assert_eq!(bounded.min(), Some(0.1));
        assert_eq!(bounded.max(), Some(30.0));
        assert_eq!(bounded.decimal_places(), Some(5));

        let neg_zero_max = NumberRule::NONE.with_max(-0.0).unwrap();
        assert_eq!(neg_zero_max.max().unwrap().to_bits(), 0.0_f64.to_bits());

        for bad in [
            NumberRule::NONE.with_min(f64::NAN),
            NumberRule::NONE.with_min(f64::INFINITY),
            NumberRule::NONE.with_min(f64::NEG_INFINITY),
            NumberRule::NONE.with_max(f64::NAN),
            NumberRule::NONE.with_max(f64::INFINITY),
            NumberRule::NONE.with_bounds(f64::NAN, 1.0),
            NumberRule::NONE.with_bounds(0.0, f64::INFINITY),
        ] {
            let error = bad.unwrap_err();
            assert_eq!(error, RuleError::NonFiniteBound);
            assert_eq!(error.to_string(), "setting bound must be finite");
        }

        let inverted = NumberRule::NONE.with_bounds(5.0, 1.0).unwrap_err();
        assert_eq!(inverted, RuleError::InvertedBounds);
        assert_eq!(
            inverted.to_string(),
            "setting lower bound exceeds upper bound"
        );
        assert_eq!(
            NumberRule::NONE.with_min(5.0).unwrap().with_max(4.0),
            Err(RuleError::InvertedBounds)
        );

        let deep = NumberRule::NONE.with_decimal_places(16).unwrap_err();
        assert_eq!(deep, RuleError::PrecisionOutOfRange(16));
        assert_eq!(
            deep.to_string(),
            "rounding precision 16 exceeds maximum of 15 decimal places"
        );
    }

    #[test]
    fn number_rule_applies_bounds_round_ties_even_and_preserves_large_integers() {
        let round5 = NumberRule::NEEVIEW_ROUND;
        assert_eq!(round5.apply(0.55 + 0.05), Some(0.6));
        assert_eq!(round5.apply(0.7 + 0.1), Some(0.8));
        assert_eq!(round5.apply(0.6 - 0.05), Some(0.55));
        assert_eq!(round5.apply(1.15 - 1.0), Some(0.15));

        // Round-half-to-even midpoints at 5 decimal places and 0 decimal places.
        assert_eq!(round5.apply(0.000_005), Some(0.0));
        assert_eq!(round5.apply(0.000_015), Some(0.000_02));
        assert_eq!(round5.apply(0.000_025), Some(0.000_02));
        assert_eq!(round5.apply(1.000_005), Some(1.0));
        assert_eq!(round5.apply(-0.000_005), Some(0.0));
        assert_eq!(round5.apply(-0.000_015), Some(-0.000_02));
        assert_eq!(round5.apply(-0.000_025), Some(-0.000_02));

        let round0 = NumberRule::NONE.with_decimal_places(0).unwrap();
        for (input, expected) in [
            (0.5_f64, 0.0_f64),
            (1.5, 2.0),
            (2.5, 2.0),
            (3.5, 4.0),
            (-0.5, 0.0),
            (-1.5, -2.0),
            (-2.5, -2.0),
        ] {
            let output = round0.apply(input).unwrap();
            assert_eq!(output.to_bits(), expected.to_bits(), "input {input}");
        }

        // Negative zero canonicalises to +0.0.
        for input in [-0.0, -0.000_001, -0.000_005, -5e-324] {
            assert_eq!(
                round5.apply(input).unwrap().to_bits(),
                0.0_f64.to_bits(),
                "input {input}"
            );
        }
        assert_eq!(
            NumberRule::NONE.apply(-0.0).unwrap().to_bits(),
            0.0_f64.to_bits()
        );

        // Large values where scaled magnitude >= 2^52 stay exact and never overflow.
        let round15 = NumberRule::NONE.with_decimal_places(15).unwrap();
        assert_eq!(
            round5.apply(100_000_000_000_003.0),
            Some(100_000_000_000_003.0)
        );
        assert_eq!(round15.apply(1_000_002.0), Some(1_000_002.0));
        for huge in [
            SCALED_ROUND_LIMIT,
            1e16,
            -1e16,
            1e305,
            -1e305,
            f64::MAX,
            f64::MIN,
        ] {
            assert_eq!(round5.apply(huge), Some(huge), "round5 {huge}");
            assert_eq!(round15.apply(huge), Some(huge), "round15 {huge}");
        }

        // Non-finite inputs are rejected.
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(round5.apply(bad), None);
            assert_eq!(NumberRule::NONE.apply(bad), None);
        }

        // Bounds clamping followed by rounding.
        let interval = NumberRule::NEEVIEW_ROUND.with_min(0.1).unwrap();
        assert_eq!(interval.apply(0.0), Some(0.1));
        assert_eq!(interval.apply(-5.0), Some(0.1));
        assert_eq!(interval.apply(0.149_999_999_999_999_9), Some(0.15));

        let thickness = NumberRule::NEEVIEW_ROUND.with_bounds(15.0, 50.0).unwrap();
        assert_eq!(thickness.apply(10.0), Some(15.0));
        assert_eq!(thickness.apply(60.0), Some(50.0));
        assert_eq!(thickness.apply(25.123_456), Some(25.123_46));
    }

    #[test]
    fn number_rule_apply_is_bit_exact_idempotent() {
        let rules = [
            NumberRule::NONE,
            NumberRule::NEEVIEW_ROUND,
            NumberRule::NEEVIEW_ROUND.with_min(0.1).unwrap(),
            NumberRule::NEEVIEW_ROUND
                .with_bounds(0.123_454, 0.123_456)
                .unwrap(),
            NumberRule::NONE.with_decimal_places(0).unwrap(),
            NumberRule::NONE.with_decimal_places(15).unwrap(),
        ];
        let samples = [
            -1e305,
            -1e16,
            -SCALED_ROUND_LIMIT,
            -100_000_000_000_003.0,
            -1.000_005,
            -0.000_015,
            -0.000_001,
            -5e-324,
            -0.0,
            0.0,
            5e-324,
            0.000_005,
            0.000_015,
            0.000_025,
            0.123_455,
            0.55 + 0.05,
            1.000_005,
            4.828_963_207_999_251,
            SCALED_ROUND_LIMIT / 1e5,
            100_000_000_000_003.0,
            1_000_002.0,
            SCALED_ROUND_LIMIT,
            1e16,
            1e305,
        ];
        for rule in rules {
            for value in samples {
                let once = rule.apply(value).unwrap();
                let twice = rule.apply(once).unwrap();
                assert_eq!(
                    once.to_bits(),
                    twice.to_bits(),
                    "rule {rule:?}, input {value}, once {once}, twice {twice}"
                );
            }
        }
    }

    #[test]
    fn integer_rule_validates_bounds_and_clamps() {
        assert_eq!(IntegerRule::default(), IntegerRule::NONE);
        assert_eq!(IntegerRule::NONE.min(), None);
        assert_eq!(IntegerRule::NONE.max(), None);
        assert_eq!(IntegerRule::NONE.apply(i64::MIN), i64::MIN);
        assert_eq!(IntegerRule::NONE.apply(i64::MAX), i64::MAX);

        let nonneg = IntegerRule::NONE.with_min(0).unwrap();
        assert_eq!(nonneg.min(), Some(0));
        assert_eq!(nonneg.max(), None);
        assert_eq!(nonneg.apply(i64::MIN), 0);
        assert_eq!(nonneg.apply(-1), 0);
        assert_eq!(nonneg.apply(0), 0);
        assert_eq!(nonneg.apply(8), 8);

        let capped = IntegerRule::NONE.with_max(100).unwrap();
        assert_eq!(capped.min(), None);
        assert_eq!(capped.max(), Some(100));
        assert_eq!(capped.apply(i64::MAX), 100);
        assert_eq!(capped.apply(50), 50);

        let quality = IntegerRule::NONE.with_bounds(5, 100).unwrap();
        assert_eq!(quality.min(), Some(5));
        assert_eq!(quality.max(), Some(100));
        assert_eq!(quality.apply(4), 5);
        assert_eq!(quality.apply(50), 50);
        assert_eq!(quality.apply(101), 100);

        assert_eq!(
            IntegerRule::NONE.with_bounds(10, 9),
            Err(RuleError::InvertedBounds)
        );
        assert_eq!(
            IntegerRule::NONE.with_min(10).unwrap().with_max(9),
            Err(RuleError::InvertedBounds)
        );
    }

    #[test]
    fn setting_constructors_build_expected_variants_and_values() {
        let plain_num = Setting::number(1.25);
        assert_eq!(
            plain_num,
            Setting::Number {
                value: 1.25,
                rule: NumberRule::NONE
            }
        );
        assert_eq!(plain_num.value(), Scalar::Number(1.25));

        let rounded_num = Setting::number_with(0.5, NumberRule::NEEVIEW_ROUND);
        assert_eq!(rounded_num.value(), Scalar::Number(0.5));

        let plain_int = Setting::integer(8);
        assert_eq!(
            plain_int,
            Setting::Integer {
                value: 8,
                rule: IntegerRule::NONE
            }
        );
        assert_eq!(plain_int.value(), Scalar::Integer(8));

        let bounded_int = Setting::integer_with(8, IntegerRule::NONE.with_min(0).unwrap());
        assert_eq!(bounded_int.value(), Scalar::Integer(8));
    }
}
