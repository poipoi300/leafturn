//! The named fields accepted by `Execute` and advertised in the SDK.

use std::time::Duration;

use lt_command::{Argument, Direction, LineBreakStop, ScrollPage, ScrollPattern};
use lt_core::stretch::{StretchCycle, StretchMode};
use mlua::{Error, Table, Value};

use crate::runtime::describe;

/// The editor type of a structured command parameter field.
#[derive(Clone, Copy, Debug)]
pub enum ParameterFieldType {
    /// A Luau boolean.
    Boolean,
    /// A Luau number with any bounds checked by the host.
    Number {
        /// The requirement to show when the host rejects a value.
        requirement: &'static str,
    },
    /// A case-sensitive string from a fixed set.
    Choice(&'static [&'static str]),
}

/// One required field in a structured command parameter.
#[derive(Clone, Copy, Debug)]
pub struct ParameterField {
    /// The key used in the Luau table.
    pub name: &'static str,
    /// The type of the value.
    pub kind: ParameterFieldType,
}

/// A named record accepted as a command parameter.
#[derive(Clone, Copy, Debug)]
pub struct StructuredParameter {
    /// A name derived from the command's argument kind.
    pub name: &'static str,
    /// The full set of required fields.
    pub fields: &'static [ParameterField],
}

#[derive(Clone, Copy)]
pub(crate) struct StructuredBinding {
    pub(super) shape: StructuredParameter,
    from_fields: fn(&Table, &str) -> mlua::Result<Argument>,
}

impl StructuredBinding {
    pub(crate) fn decode(self, action: &str, value: &Value) -> mlua::Result<Argument> {
        let parameter = format!("{action}: its {} parameter", self.shape.name);
        let Value::Table(table) = value else {
            return Err(Error::runtime(format!(
                "{parameter} expects a table, got {}",
                describe(value)
            )));
        };
        // mlua's table pairs and raw_get bypass Luau's metamethods.
        for pair in table.pairs::<Value, Value>() {
            let (key, _) = pair?;
            if let Value::String(text) = &key {
                let bytes = text.as_bytes();
                if self
                    .shape
                    .fields
                    .iter()
                    .any(|field| bytes == field.name.as_bytes())
                {
                    continue;
                }
            }
            return Err(Error::runtime(format!(
                "{parameter} has unknown field {}",
                describe(&key)
            )));
        }
        (self.from_fields)(table, &parameter)
    }
}

struct Field<T> {
    kind: ParameterFieldType,
    parse: fn(&Value) -> Option<T>,
}

impl<T> Field<T> {
    fn read(&self, table: &Table, parameter: &str, field: &str) -> mlua::Result<T> {
        let value: Value = table.raw_get(field)?;
        (self.parse)(&value).ok_or_else(|| {
            let requirement = match self.kind {
                ParameterFieldType::Boolean => "a boolean".into(),
                ParameterFieldType::Number { requirement } => requirement.into(),
                ParameterFieldType::Choice(members) => format!("one of {}", members.join(", ")),
            };
            Error::runtime(format!(
                "{parameter} field '{field}' expects {requirement}, got {}",
                describe(&value)
            ))
        })
    }
}

macro_rules! choices {
    ($kind:ident { $($member:ident),+ $(,)? }) => {
        Field {
            kind: ParameterFieldType::Choice(&[$(stringify!($member)),+]),
            parse: |value| {
                let bytes = value.as_string()?.as_bytes();
                let members = [$((stringify!($member), $kind::$member)),+];
                members.into_iter().find_map(|(name, member)| (bytes == name.as_bytes()).then_some(member))
            },
        }
    };
}

const DIRECTION: Field<Direction> = choices!(Direction {
    Up,
    Down,
    Left,
    Right
});
const PATTERN: Field<ScrollPattern> = choices!(ScrollPattern {
    NType,
    ZType,
    Diagonal,
    Vertical,
    Horizontal
});
const STOP_AT: Field<LineBreakStop> = choices!(LineBreakStop { Line, Page });

const BOOLEAN: Field<bool> = Field {
    kind: ParameterFieldType::Boolean,
    parse: Value::as_boolean,
};

const SCROLL_FRACTION: Field<f64> = Field {
    kind: ParameterFieldType::Number {
        requirement: "a number from 0.1 to 1",
    },
    parse: |value| number(value).filter(|&number| scroll_fraction(number)),
};

const FRACTION: Field<f64> = Field {
    kind: ParameterFieldType::Number {
        requirement: "a number from 0 to 1",
    },
    parse: |value| number(value).filter(|&number| fraction(number)),
};

const END_MARGIN: Field<f64> = Field {
    kind: ParameterFieldType::Number {
        requirement: "a finite nonnegative number",
    },
    parse: |value| number(value).filter(|&number| end_margin(number)),
};

const STOP_SECONDS: Field<f64> = Field {
    kind: ParameterFieldType::Number {
        requirement: "a finite nonnegative duration in seconds",
    },
    parse: |value| number(value).filter(|&number| stop_seconds(number)),
};

const DEGREES: Field<i32> = Field {
    kind: ParameterFieldType::Number {
        requirement: "a whole number from 0 to 180",
    },
    parse: |value| {
        let degrees = number(value)?;
        if !degrees_valid(degrees) || degrees.fract() != 0.0 {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)]
        let degrees = degrees as i32;
        Some(degrees)
    },
};

fn scroll_fraction(number: f64) -> bool {
    (0.1..=1.0).contains(&number)
}

fn fraction(number: f64) -> bool {
    (0.0..=1.0).contains(&number)
}

fn end_margin(number: f64) -> bool {
    number.is_finite() && number >= 0.0
}

fn stop_seconds(number: f64) -> bool {
    Duration::try_from_secs_f64(number).is_ok()
}

fn degrees_valid(degrees: f64) -> bool {
    (0.0..=180.0).contains(&degrees)
}

#[cfg(all(unix, feature = "worker"))]
pub(super) fn valid_argument(argument: Argument) -> bool {
    match argument {
        Argument::ScrollPage(parameters) => {
            scroll_fraction(parameters.fraction)
                && end_margin(parameters.end_margin)
                && stop_seconds(parameters.stop_seconds)
        }
        Argument::Pan { fraction: step, .. } | Argument::Zoom { fraction: step, .. } => {
            fraction(step)
        }
        Argument::Rotate { degrees, .. } => degrees_valid(f64::from(degrees)),
        Argument::StretchCycle(_) | Argument::Focus { .. } => true,
        _ => false,
    }
}

fn number(value: &Value) -> Option<f64> {
    match value {
        // Fraction and angle ranges are small enough to reject rounded integers,
        // while margins and durations are stored as f64.
        Value::Integer(number) => Some(*number as f64),
        Value::Number(number) => Some(*number),
        _ => None,
    }
}

// Each field declaration provides its key, runtime validator and SDK type.
macro_rules! record {
    ($binding:ident, $name:ident { $($field:ident: $validator:ident),+ $(,)? } => $argument:expr) => {
        pub(super) const $binding: StructuredBinding = StructuredBinding {
            shape: StructuredParameter {
                name: stringify!($name),
                fields: &[$(ParameterField { name: stringify!($field), kind: $validator.kind }),+],
            },
            from_fields: |table, parameter| {
                $(let $field = $validator.read(table, parameter, stringify!($field))?;)+
                Ok($argument)
            },
        };
    };
}

record!(SCROLL_PAGE, ScrollPage {
    reversible: BOOLEAN,
    pattern: PATTERN,
    fraction: SCROLL_FRACTION,
    end_margin: END_MARGIN,
    stop_seconds: STOP_SECONDS,
    stop_at: STOP_AT,
    pages_as_one: BOOLEAN,
} => Argument::ScrollPage(ScrollPage {
    reversible, pattern, fraction, end_margin, stop_seconds, stop_at, pages_as_one,
}));

record!(STRETCH_CYCLE, StretchCycle {
    wrap: BOOLEAN,
    actual_size: BOOLEAN,
    fit: BOOLEAN,
    fill: BOOLEAN,
    match_area: BOOLEAN,
    fit_height: BOOLEAN,
    fit_width: BOOLEAN,
} => Argument::StretchCycle(StretchCycle {
    wrap,
    enabled: StretchMode::ORDER.map(|mode| match mode {
        StretchMode::ActualSize => actual_size,
        StretchMode::Fit => fit,
        StretchMode::Fill => fill,
        StretchMode::MatchArea => match_area,
        StretchMode::FitHeight => fit_height,
        StretchMode::FitWidth => fit_width,
    }),
}));

record!(PAN, Pan {
    direction: DIRECTION,
    fraction: FRACTION,
    allow_cross_scroll: BOOLEAN,
} => Argument::Pan { direction, fraction, allow_cross_scroll });

record!(ZOOM, Zoom {
    fraction: FRACTION,
    snap_to_default: BOOLEAN,
} => Argument::Zoom { fraction, snap_to_default });

record!(ROTATE, Rotate {
    degrees: DEGREES,
    stretch: BOOLEAN,
} => Argument::Rotate { degrees, stretch });

record!(FOCUS, Focus {
    close_panels: BOOLEAN,
    toggle: BOOLEAN,
} => Argument::Focus { close_panels, toggle });
