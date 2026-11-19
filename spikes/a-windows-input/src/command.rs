//! The control protocol: one command per line on a FIFO or file.
//!
//! The orchestration scripts cannot reach inside the probe, so they write
//! these lines and read the event stream for the effect.

use std::path::PathBuf;
use std::str::FromStr;

/// Which text field takes focus for the IME scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// The probe's own field, which logs every input-method call.
    Probe,
    /// Kit's `Input` component.
    Kit,
}

/// One instruction for the running probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Log the state of every window: scale, bounds, focus, fields.
    Snapshot,
    /// Open a second reader window.
    OpenWindow,
    /// Move a panel into its own window.
    Detach(String),
    /// Put the floating window's panel back where it came from.
    Attach(String),
    /// Write the layout as TOML to a path.
    DumpLayout(PathBuf),
    /// Rebuild every window from a layout file.
    RestoreLayout(PathBuf),
    /// Put text on the clipboard.
    ClipboardWriteText(String),
    /// Put a generated image on the clipboard.
    ClipboardWriteImage,
    /// Read the clipboard and log what it holds.
    ClipboardRead,
    /// Move focus to the next region, as F6 does.
    FocusCycle,
    /// Focus a text field.
    FocusField(Field),
    /// Close every window and exit.
    Quit,
}

/// Why a line is not a command.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    /// The line is empty.
    #[error("empty command")]
    Empty,
    /// The verb is not known.
    #[error("unknown command {0:?}")]
    Unknown(String),
    /// The verb needs an argument.
    #[error("command {0:?} needs an argument")]
    MissingArgument(&'static str),
    /// The verb takes no argument.
    #[error("command {0:?} takes no argument")]
    UnexpectedArgument(&'static str),
    /// A field name that is neither `probe` nor `kit`.
    #[error("unknown field {0:?}; expected probe or kit")]
    UnknownField(String),
}

impl FromStr for Command {
    type Err = CommandError;

    fn from_str(line: &str) -> Result<Self, Self::Err> {
        let line = line.trim();
        if line.is_empty() {
            return Err(CommandError::Empty);
        }
        let (verb, argument) = match line.split_once(char::is_whitespace) {
            Some((verb, rest)) => (verb, Some(rest.trim_start())),
            None => (line, None),
        };
        let bare = |name: &'static str, command: Command| match argument {
            None => Ok(command),
            Some(_) => Err(CommandError::UnexpectedArgument(name)),
        };
        let needs = |name: &'static str| argument.ok_or(CommandError::MissingArgument(name));
        match verb {
            "snapshot" => bare("snapshot", Command::Snapshot),
            "window.open" => bare("window.open", Command::OpenWindow),
            "panel.detach" => Ok(Command::Detach(needs("panel.detach")?.to_owned())),
            "panel.attach" => Ok(Command::Attach(needs("panel.attach")?.to_owned())),
            "layout.dump" => Ok(Command::DumpLayout(needs("layout.dump")?.into())),
            "layout.restore" => Ok(Command::RestoreLayout(needs("layout.restore")?.into())),
            "clipboard.write-text" => Ok(Command::ClipboardWriteText(
                needs("clipboard.write-text")?.to_owned(),
            )),
            "clipboard.write-image" => bare("clipboard.write-image", Command::ClipboardWriteImage),
            "clipboard.read" => bare("clipboard.read", Command::ClipboardRead),
            "focus.cycle" => bare("focus.cycle", Command::FocusCycle),
            "focus.field" => match needs("focus.field")? {
                "probe" => Ok(Command::FocusField(Field::Probe)),
                "kit" => Ok(Command::FocusField(Field::Kit)),
                other => Err(CommandError::UnknownField(other.to_owned())),
            },
            "quit" => bare("quit", Command::Quit),
            other => Err(CommandError::Unknown(other.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Command, CommandError> {
        line.parse()
    }

    #[test]
    fn bare_verbs_parse() {
        assert_eq!(parse("snapshot"), Ok(Command::Snapshot));
        assert_eq!(parse("window.open"), Ok(Command::OpenWindow));
        assert_eq!(
            parse("clipboard.write-image"),
            Ok(Command::ClipboardWriteImage)
        );
        assert_eq!(parse("clipboard.read"), Ok(Command::ClipboardRead));
        assert_eq!(parse("focus.cycle"), Ok(Command::FocusCycle));
        assert_eq!(parse("quit"), Ok(Command::Quit));
    }

    #[test]
    fn verbs_with_an_argument_keep_it_whole_including_spaces() {
        assert_eq!(
            parse("panel.detach bookshelf"),
            Ok(Command::Detach("bookshelf".into()))
        );
        assert_eq!(
            parse("panel.attach float-1"),
            Ok(Command::Attach("float-1".into()))
        );
        assert_eq!(
            parse("layout.dump /tmp/a b/layout.toml"),
            Ok(Command::DumpLayout("/tmp/a b/layout.toml".into()))
        );
        assert_eq!(
            parse("layout.restore  /tmp/l.toml "),
            Ok(Command::RestoreLayout("/tmp/l.toml".into()))
        );
        assert_eq!(
            parse("clipboard.write-text 日本語 text"),
            Ok(Command::ClipboardWriteText("日本語 text".into()))
        );
    }

    #[test]
    fn fields_are_probe_or_kit() {
        assert_eq!(
            parse("focus.field probe"),
            Ok(Command::FocusField(Field::Probe))
        );
        assert_eq!(
            parse("focus.field kit"),
            Ok(Command::FocusField(Field::Kit))
        );
        assert_eq!(
            parse("focus.field x"),
            Err(CommandError::UnknownField("x".into()))
        );
    }

    #[test]
    fn malformed_lines_say_what_is_wrong() {
        assert_eq!(parse("  "), Err(CommandError::Empty));
        assert_eq!(
            parse("explode"),
            Err(CommandError::Unknown("explode".into()))
        );
        assert_eq!(
            parse("panel.detach"),
            Err(CommandError::MissingArgument("panel.detach"))
        );
        assert_eq!(
            parse("snapshot now"),
            Err(CommandError::UnexpectedArgument("snapshot"))
        );
        for error in [
            CommandError::Empty,
            CommandError::MissingArgument("x"),
            CommandError::UnexpectedArgument("x"),
            CommandError::UnknownField("x".into()),
        ] {
            assert!(!error.to_string().is_empty());
        }
    }
}
