//! Command-line arguments of the probe.

use std::path::PathBuf;

/// What the user asked the probe to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// Where to write the event log.
    pub events: Option<PathBuf>,
    /// A FIFO or file of control commands.
    pub control: Option<PathBuf>,
    /// A layout file to restore instead of the built-in layout.
    pub restore: Option<PathBuf>,
    /// Where the drag-out sample file is created.
    pub fixtures: Option<PathBuf>,
    /// Files handed over as a shell activation.
    pub files: Vec<String>,
}

/// Why the arguments cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ArgsError {
    /// An option that needs a value was last.
    #[error("option {0} needs a value")]
    MissingValue(String),
    /// An option the probe does not have.
    #[error("unknown option {0}")]
    UnknownOption(String),
}

/// Parse the arguments after the program name.
///
/// Everything after `--` is a file, so a name that starts with a dash works.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, ArgsError> {
    let mut parsed = Args::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = |option: &str| {
            args.next()
                .ok_or_else(|| ArgsError::MissingValue(option.to_owned()))
        };
        match arg.as_str() {
            "--events" => parsed.events = Some(value("--events")?.into()),
            "--control" => parsed.control = Some(value("--control")?.into()),
            "--restore" => parsed.restore = Some(value("--restore")?.into()),
            "--fixtures" => parsed.fixtures = Some(value("--fixtures")?.into()),
            "--" => {
                parsed.files.extend(args.by_ref());
                break;
            }
            option if option.starts_with("--") => {
                return Err(ArgsError::UnknownOption(option.to_owned()));
            }
            file => parsed.files.push(file.to_owned()),
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Args, ArgsError> {
        parse(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn options_and_files_are_separated() {
        let args =
            parse_strs(&["--events", "e.jsonl", "--control", "c", "a.cbz", "b.cbz"]).unwrap();
        assert_eq!(args.events, Some("e.jsonl".into()));
        assert_eq!(args.control, Some("c".into()));
        assert_eq!(args.files, ["a.cbz", "b.cbz"]);
    }

    #[test]
    fn restore_and_fixtures_take_paths() {
        let args = parse_strs(&["--restore", "l.toml", "--fixtures", "/tmp/f"]).unwrap();
        assert_eq!(args.restore, Some("l.toml".into()));
        assert_eq!(args.fixtures, Some("/tmp/f".into()));
    }

    #[test]
    fn everything_after_a_double_dash_is_a_file() {
        let args = parse_strs(&["--", "--events", "-x.cbz"]).unwrap();
        assert_eq!(args.files, ["--events", "-x.cbz"]);
        assert_eq!(args.events, None);
    }

    #[test]
    fn a_missing_value_and_an_unknown_option_are_errors() {
        assert_eq!(
            parse_strs(&["--events"]),
            Err(ArgsError::MissingValue("--events".into()))
        );
        assert_eq!(
            parse_strs(&["--nope"]),
            Err(ArgsError::UnknownOption("--nope".into()))
        );
        assert!(
            ArgsError::MissingValue("x".into())
                .to_string()
                .contains("x")
        );
    }
}
