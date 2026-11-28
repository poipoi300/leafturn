//! What `nv.Command.<name>` stands for, shared by the runtime, the
//! `.nvjs` report and the editor definitions.

use lt_command::{
    Argument, ArgumentKind, Background, CommandId, DeferredPhase, Disposition, LegacyName,
    LegacyResolution, ParameterSchema, ToggleMode, resolve_neeview,
};
use lt_core::book_setting::ReadOrder;

mod structured;

use structured::{FOCUS, PAN, ROTATE, SCROLL_PAGE, STRETCH_CYCLE, StructuredBinding, ZOOM};
pub use structured::{ParameterField, ParameterFieldType, StructuredParameter};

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

/// The action behind a command name a script uses.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Target {
    /// A registered action, and the argument the NeeView name implies.
    Action {
        /// The action.
        id: CommandId,
        /// What `Execute()` without an argument passes.
        preset: Option<Argument>,
    },
    /// A known name a script cannot run here, and why.
    Unavailable(String),
}

/// Resolves a Leafturn ID such as `page.next` or a NeeView 46.3 name such as
/// `NextPage`, with its retired aliases. `None` for a name neither knows.
pub(crate) fn target(name: &str) -> Option<Target> {
    if let Some(id) = CommandId::from_dotted(name) {
        return Some(Target::Action { id, preset: None });
    }
    Some(match resolve_neeview(name).ok()? {
        LegacyResolution::Command {
            base: LegacyName::Registered { id, binding },
            clone: None,
            ..
        } => Target::Action {
            id,
            preset: binding.argument,
        },
        LegacyResolution::Command {
            base: LegacyName::Registered { .. },
            clone: Some(_),
            ..
        } => Target::Unavailable(format!(
            "`{name}` is a clone, whose parameters live with its bindings; scripts cannot run clones yet"
        )),
        LegacyResolution::Command {
            base: LegacyName::Disposed { disposition, .. },
            ..
        } => Target::Unavailable(format!("`{name}` {}", unavailable(disposition))),
        LegacyResolution::Script(_) => Target::Unavailable(format!(
            "`{name}` runs another script; scripts cannot start scripts yet"
        )),
        LegacyResolution::Unbound => return None,
    })
}

const fn unavailable(disposition: Disposition) -> &'static str {
    match disposition {
        Disposition::Deferred(DeferredPhase::Library) => {
            "has no Leafturn action until the library beta"
        }
        Disposition::Deferred(DeferredPhase::Extensibility) => {
            "has no Leafturn action until Phase 3 delivers it"
        }
        Disposition::OsWindowSwitching => "is replaced by the window system's app switching",
        Disposition::TouchEmulationSuperseded => "is replaced by tap zones",
        Disposition::RetiredWithoutSuccessor => "was retired by NeeView without a successor",
        Disposition::MissingUpstreamSuccessor => {
            "was retired for a successor NeeView 46.3 does not have"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leafturn_ids_and_neeview_names_reach_the_same_action() {
        assert_eq!(
            target("page.next"),
            Some(Target::Action {
                id: CommandId::NextPage,
                preset: None
            })
        );
        assert_eq!(
            target("NextPage"),
            Some(Target::Action {
                id: CommandId::NextPage,
                preset: None
            })
        );
        assert_eq!(
            target("SetBackgroundBlack"),
            Some(Target::Action {
                id: CommandId::SetBackground,
                preset: Some(Argument::Background(Background::Black))
            })
        );
        assert_eq!(
            target("CancelFullScreen"),
            Some(Target::Action {
                id: CommandId::Fullscreen,
                preset: Some(Argument::Toggle(ToggleMode::Off))
            })
        );
        assert_eq!(target("NoSuchCommand"), None);
        assert_eq!(target(""), None);
    }

    #[test]
    fn known_names_without_an_action_say_why() {
        for (name, reason) in [
            ("NextPage:2", "is a clone"),
            ("Script_Volume", "runs another script"),
            ("SaveSetting", "until the library beta"),
            ("ToggleMediaPlay", "until Phase 3"),
            ("FocusNextApp", "app switching"),
            ("TouchEmulate", "tap zones"),
            ("ToggleVisibleTitleBar", "without a successor"),
        ] {
            let Some(Target::Unavailable(message)) = target(name) else {
                panic!("{name} should be unavailable");
            };
            assert!(message.starts_with(&format!("`{name}` ")), "{message}");
            assert!(message.contains(reason), "{message}");
        }
        assert!(unavailable(Disposition::MissingUpstreamSuccessor).contains("46.3"));
    }
}
