//! Runtime and SDK types for callable command parameters.

use lt_command::{Argument, ArgumentKind, Background, CommandId, ParameterSchema, ToggleMode};
use lt_core::book_setting::ReadOrder;

use super::structured::{FOCUS, PAN, ROTATE, SCROLL_PAGE, STRETCH_CYCLE, StructuredBinding, ZOOM};
pub use super::structured::{ParameterField, ParameterFieldType, StructuredParameter};
use super::{Target, target};

/// An explicit Luau argument the script host can decode.
#[derive(Clone, Copy, Debug)]
pub enum CommandParameter {
    /// A boolean.
    Boolean,
    /// A one-based whole page number.
    PageNumber,
    /// A case-sensitive string from a fixed set.
    Choice {
        /// Name of the parameter type.
        name: &'static str,
        /// Accepted spellings paired with their decoded arguments.
        members: &'static [(&'static str, Argument)],
    },
    /// A table with named fields.
    Structured(StructuredParameter),
}

/// The arguments supported by a command spelling's `Execute` method.
#[derive(Clone, Copy, Debug)]
pub enum ExecuteParameter {
    /// Only omission or `nil`, including when the spelling supplies a preset.
    DefaultOnly,
    /// Omission, `nil` or an explicit override.
    Optional(CommandParameter),
    /// An explicit value must be supplied.
    Required(CommandParameter),
}

/// A registered spelling understood by the runtime and its callable shape.
#[derive(Clone, Copy, Debug)]
pub struct CommandBinding {
    /// A Leafturn ID or a NeeView command name.
    pub name: &'static str,
    /// Absent when the runtime can resolve the name but cannot construct an
    /// invocation without a parameter it cannot decode.
    pub execute: Option<ExecuteParameter>,
}

/// Enumerates registered spellings, including aliases that the runtime
/// resolves to an action. Disposed names, clones and scripts are excluded.
pub fn command_bindings() -> impl Iterator<Item = CommandBinding> {
    CommandId::all()
        .iter()
        .flat_map(|spec| std::iter::once(spec.id.as_str()).chain(spec.aliases()))
        .filter_map(|name| {
            let Target::Action { id, preset } = target(name)? else {
                return None;
            };
            let spec = id.spec();
            let parameter = parameter_kind(spec.parameters)
                .and_then(|kind| parameter_binding(kind).parameter());
            let execute = match (spec.invocation(preset).is_ok(), parameter) {
                (true, None) => Some(ExecuteParameter::DefaultOnly),
                (true, Some(parameter)) => Some(ExecuteParameter::Optional(parameter)),
                (false, Some(parameter)) => Some(ExecuteParameter::Required(parameter)),
                (false, None) => None,
            };
            Some(CommandBinding { name, execute })
        })
}

pub(crate) const fn parameter_kind(schema: ParameterSchema) -> Option<ArgumentKind> {
    match schema {
        ParameterSchema::None => None,
        ParameterSchema::Optional(default) => Some(default.kind()),
        ParameterSchema::Required(kind) => Some(kind),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ParameterBinding {
    Boolean(fn(bool) -> Argument),
    PageNumber,
    Choice {
        name: &'static str,
        members: &'static [(&'static str, Argument)],
    },
    Structured(StructuredBinding),
    Unsupported,
}

impl ParameterBinding {
    const fn parameter(self) -> Option<CommandParameter> {
        match self {
            Self::Boolean(_) => Some(CommandParameter::Boolean),
            Self::PageNumber => Some(CommandParameter::PageNumber),
            Self::Choice { name, members } => Some(CommandParameter::Choice { name, members }),
            Self::Structured(binding) => Some(CommandParameter::Structured(binding.shape)),
            Self::Unsupported => None,
        }
    }
}

pub(crate) const fn parameter_binding(kind: ArgumentKind) -> ParameterBinding {
    match kind {
        ArgumentKind::Reversible => ParameterBinding::Boolean(Argument::Reversible),
        ArgumentKind::PageModeLoop => ParameterBinding::Boolean(Argument::PageModeLoop),
        ArgumentKind::StretchToggle => ParameterBinding::Boolean(Argument::StretchToggle),
        ArgumentKind::PageNumber => ParameterBinding::PageNumber,
        ArgumentKind::ReadOrder => ParameterBinding::Choice {
            name: "ReadOrder",
            members: &[
                ("RightToLeft", Argument::ReadOrder(ReadOrder::RightToLeft)),
                ("LeftToRight", Argument::ReadOrder(ReadOrder::LeftToRight)),
            ],
        },
        ArgumentKind::Toggle => ParameterBinding::Choice {
            name: "Toggle",
            members: &[
                ("Toggle", Argument::Toggle(ToggleMode::Toggle)),
                ("On", Argument::Toggle(ToggleMode::On)),
                ("Off", Argument::Toggle(ToggleMode::Off)),
            ],
        },
        ArgumentKind::Background => ParameterBinding::Choice {
            name: "Background",
            members: &[
                ("Themed", Argument::Background(Background::Themed)),
                ("Black", Argument::Background(Background::Black)),
                ("White", Argument::Background(Background::White)),
                ("Auto", Argument::Background(Background::Auto)),
            ],
        },
        ArgumentKind::ScrollPage => ParameterBinding::Structured(SCROLL_PAGE),
        ArgumentKind::StretchCycle => ParameterBinding::Structured(STRETCH_CYCLE),
        ArgumentKind::Pan => ParameterBinding::Structured(PAN),
        ArgumentKind::Zoom => ParameterBinding::Structured(ZOOM),
        ArgumentKind::Rotate => ParameterBinding::Structured(ROTATE),
        ArgumentKind::Focus => ParameterBinding::Structured(FOCUS),
        ArgumentKind::EffectProfile | ArgumentKind::StripOrientation => {
            ParameterBinding::Unsupported
        }
    }
}

/// Checks a returned argument against the effective values the facade can
/// produce, after the command registry has checked its parameter kind.
#[cfg(all(unix, feature = "worker"))]
pub(crate) fn valid_script_argument(
    spec: &lt_command::CommandSpec,
    argument: Option<Argument>,
) -> bool {
    let Some(argument) = argument else {
        return true;
    };
    if spec.parameters == ParameterSchema::Optional(argument)
        || spec
            .legacy
            .iter()
            .any(|binding| binding.argument == Some(argument))
    {
        return true;
    }
    match parameter_binding(argument.kind()) {
        ParameterBinding::Boolean(_) => true,
        ParameterBinding::PageNumber => {
            matches!(argument, Argument::PageNumber(number) if number >= 1 && i64::try_from(number).is_ok())
        }
        ParameterBinding::Choice { members, .. } => {
            members.iter().any(|&(_, member)| member == argument)
        }
        ParameterBinding::Structured(_) => super::structured::valid_argument(argument),
        ParameterBinding::Unsupported => false,
    }
}
