//! Effect representation shared by the worker and its parent.

use lt_command::{
    Argument, Background, Direction, LineBreakStop, ScrollPage, ScrollPattern, ToggleMode,
};
use lt_core::{book_setting::ReadOrder, stretch::StretchCycle, strip::StripOrientation};
use serde::{Deserialize, Serialize};

use crate::{Operation, Scalar};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum WireOperation {
    SetConfig {
        path: String,
        value: Scalar,
    },
    Execute {
        id: String,
        argument: Option<WireArgument>,
    },
    Message(String),
    Toast(String),
}

impl From<Operation> for WireOperation {
    fn from(operation: Operation) -> Self {
        match operation {
            Operation::SetConfig { path, value } => Self::SetConfig { path, value },
            Operation::Execute(invocation) => Self::Execute {
                id: invocation.id().as_str().to_owned(),
                argument: invocation.argument().map(WireArgument),
            },
            Operation::Message(text) => Self::Message(text),
            Operation::Toast(text) => Self::Toast(text),
        }
    }
}

#[cfg(unix)]
impl WireOperation {
    pub(super) fn validate(
        self,
        config: &crate::Config,
        grants: &std::collections::BTreeSet<crate::Grant>,
    ) -> Option<Operation> {
        use crate::Grant;
        Some(match self {
            Self::SetConfig { path, value } if grants.contains(&Grant::Config) => {
                let setting = crate::runtime::SettingType::from(config.get(&path)?);
                if !setting.accepts_scalar(&value) {
                    return None;
                }
                Operation::SetConfig { path, value }
            }
            Self::Execute { id, argument } if grants.contains(&Grant::Command) => {
                let id = lt_command::CommandId::from_dotted(&id)?;
                let argument = argument.map(|argument| argument.0);
                let invocation = id.spec().invocation(argument).ok()?;
                if invocation.argument() != argument
                    || !crate::command::valid_script_argument(id.spec(), argument)
                {
                    return None;
                }
                Operation::Execute(invocation)
            }
            Self::Message(text) if grants.contains(&Grant::Message) => Operation::Message(text),
            Self::Toast(text) if grants.contains(&Grant::Message) => Operation::Toast(text),
            _ => return None,
        })
    }
}

// Serde's remote derives keep the IPC schema here and the command and
// core types independent of serialization.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct WireArgument(#[serde(with = "ArgumentDef")] Argument);

#[derive(Serialize, Deserialize)]
#[serde(remote = "Argument", deny_unknown_fields)]
enum ArgumentDef {
    Reversible(bool),
    ScrollPage(#[serde(with = "ScrollPageDef")] ScrollPage),
    PageNumber(usize),
    PageModeLoop(bool),
    ReadOrder(#[serde(with = "ReadOrderDef")] ReadOrder),
    Toggle(#[serde(with = "ToggleModeDef")] ToggleMode),
    StretchCycle(#[serde(with = "StretchCycleDef")] StretchCycle),
    StretchToggle(bool),
    Pan {
        #[serde(with = "DirectionDef")]
        direction: Direction,
        fraction: f64,
        allow_cross_scroll: bool,
    },
    Zoom {
        fraction: f64,
        snap_to_default: bool,
    },
    Rotate {
        degrees: i32,
        stretch: bool,
    },
    Focus {
        close_panels: bool,
        toggle: bool,
    },
    Background(#[serde(with = "BackgroundDef")] Background),
    EffectProfile(i32),
    StripOrientation(#[serde(with = "StripOrientationDef")] StripOrientation),
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ScrollPage", deny_unknown_fields)]
struct ScrollPageDef {
    reversible: bool,
    #[serde(with = "ScrollPatternDef")]
    pattern: ScrollPattern,
    fraction: f64,
    end_margin: f64,
    stop_seconds: f64,
    #[serde(with = "LineBreakStopDef")]
    stop_at: LineBreakStop,
    pages_as_one: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "StretchCycle", deny_unknown_fields)]
struct StretchCycleDef {
    wrap: bool,
    enabled: [bool; 6],
}

macro_rules! wire_enum {
    ($name:ident, $remote:literal, $($variant:ident),+ $(,)?) => {
        #[derive(Serialize, Deserialize)]
        #[serde(remote = $remote)]
        enum $name { $($variant),+ }
    };
}

wire_enum!(DirectionDef, "Direction", Up, Down, Left, Right);
wire_enum!(
    ScrollPatternDef,
    "ScrollPattern",
    NType,
    ZType,
    Diagonal,
    Vertical,
    Horizontal
);
wire_enum!(LineBreakStopDef, "LineBreakStop", Line, Page);
wire_enum!(ReadOrderDef, "ReadOrder", RightToLeft, LeftToRight);
wire_enum!(ToggleModeDef, "ToggleMode", Toggle, On, Off);
wire_enum!(
    BackgroundDef,
    "Background",
    Themed,
    Black,
    White,
    Auto,
    Check,
    CheckDark,
    Custom
);
wire_enum!(
    StripOrientationDef,
    "StripOrientation",
    Horizontal,
    Vertical
);

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeSet;

    use lt_command::CommandId;

    use super::*;
    use crate::{Config, Grant};

    #[test]
    fn registered_defaults_and_alias_presets_round_trip() {
        let config = Config::default();
        let grants = BTreeSet::from([Grant::Command]);
        for spec in CommandId::all() {
            let arguments =
                std::iter::once(None).chain(spec.legacy.iter().map(|binding| binding.argument));
            for invocation in arguments.filter_map(|argument| spec.invocation(argument).ok()) {
                let effect = Operation::Execute(invocation);
                let bytes = serde_json::to_vec(&WireOperation::from(effect.clone())).unwrap();
                let reply: WireOperation = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(reply.validate(&config, &grants), Some(effect));
            }
        }
    }
}
