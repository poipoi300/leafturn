//! What `nv.Command.<name>` stands for, shared by the runtime, the
//! `.nvjs` report and the editor definitions.

use lt_command::{
    Argument, CommandId, DeferredPhase, Disposition, LegacyName, LegacyResolution, resolve_neeview,
};

#[cfg(feature = "runtime")]
mod binding;
#[cfg(feature = "runtime")]
mod structured;

#[cfg(all(unix, feature = "worker"))]
pub(crate) use binding::valid_script_argument;
#[cfg(feature = "runtime")]
pub use binding::{
    CommandBinding, CommandParameter, ExecuteParameter, ParameterField, ParameterFieldType,
    StructuredParameter, command_bindings,
};
#[cfg(feature = "runtime")]
pub(crate) use binding::{ParameterBinding, parameter_binding, parameter_kind};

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
    Unavailable(&'static str),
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
        } => Target::Unavailable(
            "is a clone, whose parameters live with its bindings; scripts cannot run clones yet",
        ),
        LegacyResolution::Command {
            base: LegacyName::Disposed { disposition, .. },
            ..
        } => Target::Unavailable(unavailable(disposition)),
        LegacyResolution::Script(_) => {
            Target::Unavailable("runs another script; scripts cannot start scripts yet")
        }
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
    use lt_command::{Background, ToggleMode};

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
            assert!(message.contains(reason), "{message}");
        }
        assert!(unavailable(Disposition::MissingUpstreamSuccessor).contains("46.3"));
    }
}
