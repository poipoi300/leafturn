//! Grants, triggers and source size shared by the runtime and porting report.

use std::fmt;

use lt_command::{LegacyResolution, NameError, ScriptEvent, ScriptReference, resolve_neeview};

/// Largest script source the host compiles or the importer analyzes, in bytes.
pub const MAX_SOURCE_BYTES: usize = 1 << 20;

/// An effect a script may have beyond reading its snapshot. A script
/// declares each one in its header, and its review allows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "worker", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "worker", serde(rename_all = "lowercase"))]
pub enum Grant {
    /// Change settings through `nv.Config`.
    Config,
    /// Queue reader commands through `nv.Command`.
    Command,
    /// Show on-screen messages and toasts.
    Message,
}

impl Grant {
    /// Every grant.
    pub const ALL: [Self; 3] = [Self::Config, Self::Command, Self::Message];

    /// The spelling a header declares and a review shows.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Command => "command",
            Self::Message => "message",
        }
    }

    /// Reads a declared spelling.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|grant| grant.name() == name)
    }
}

impl fmt::Display for Grant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// What starts a script run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Trigger {
    /// One of NeeView's five events. The script handling it is the file
    /// named after the event, such as `OnPageChanged`.
    Event(ScriptEvent),
    /// The script's own `Script_<stem>` command, run from a binding.
    Command(String),
}

impl Trigger {
    /// The stem of the script file this trigger runs.
    pub fn stem(&self) -> &str {
        match self {
            Self::Event(event) => event.stem(),
            Self::Command(stem) => stem,
        }
    }
}

/// Checks the complete stem against command resolution. A suffix parsed as
/// clone metadata, including zero, is part of the file name here.
pub(crate) fn script_event(stem: &str) -> Result<Option<ScriptEvent>, NameError> {
    match resolve_neeview(&format!("Script_{stem}"))? {
        LegacyResolution::Script(ScriptReference {
            stem: parsed,
            event,
            clone: None,
        }) if parsed == stem => Ok(event),
        _ => Err(NameError::InvalidScriptStem),
    }
}
