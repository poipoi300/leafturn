//! Script files, their headers, grants and reviews.
//!
//! Header tags follow NeeView 46.3's `Script/ScriptCommandSource.cs` (MIT,
//! commit 686a433), with Luau's `--` in place of `//`.

use std::collections::BTreeSet;
use std::fmt;

use lt_command::{LegacyResolution, ScriptEvent, ScriptReference, resolve_neeview};
use sha2::{Digest, Sha256};

/// Largest script source the host compiles, in bytes.
pub const MAX_SOURCE_BYTES: usize = 1 << 20;

/// An effect a script may have beyond reading its snapshot. A script
/// declares each one in its header, and its review allows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

/// Metadata from a script's leading comment block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    /// `@name`: the title a binding editor shows. The first one counts.
    pub name: Option<String>,
    /// `@description` lines, joined with newlines.
    pub description: Option<String>,
    /// `@grant`: the effects the script asks for.
    pub grants: BTreeSet<Grant>,
}

/// Why a script file cannot be loaded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LoadError {
    /// The stem cannot name a `Script_<stem>` command.
    #[error("`{0}` is not a script file name")]
    InvalidStem(String),
    /// The source is larger than [`MAX_SOURCE_BYTES`].
    #[error("the script has {0} bytes; the limit is {MAX_SOURCE_BYTES}")]
    TooLarge(usize),
    /// A `@grant` tag names no grant.
    #[error("line {line}: `{name}` is not a grant")]
    UnknownGrant {
        /// One-based line of the tag.
        line: usize,
        /// The unknown spelling.
        name: String,
    },
    /// Luau cannot compile the source.
    #[error("{0}")]
    Syntax(String),
}

/// A Luau script file the host can review and run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    stem: String,
    event: Option<ScriptEvent>,
    source: String,
    header: Header,
    digest: [u8; 32],
}

impl Script {
    /// Loads a script by its file stem. A leading byte-order mark, which
    /// Luau does not parse, is not part of the text. The source must
    /// compile; it is compiled again, from this text, for every run.
    pub fn new(stem: impl Into<String>, source: impl Into<String>) -> Result<Self, LoadError> {
        let stem = stem.into();
        let mut source = source.into();
        if source.starts_with('\u{feff}') {
            source.drain(..'\u{feff}'.len_utf8());
        }
        let name = format!("Script_{stem}");
        let event = match resolve_neeview(&name) {
            Ok(LegacyResolution::Script(ScriptReference {
                stem: parsed,
                event,
                clone: None,
            })) if parsed == stem => event,
            _ => return Err(LoadError::InvalidStem(stem)),
        };
        if source.len() > MAX_SOURCE_BYTES {
            return Err(LoadError::TooLarge(source.len()));
        }
        // Luau's lexer stops at a NUL, so the text after one would be hashed
        // and reviewed but never compiled; a leading one reads as bytecode.
        if let Some(at) = source.find('\0') {
            return Err(LoadError::Syntax(format!(
                "byte {at} is a NUL character, which ends the script for Luau"
            )));
        }
        let header = parse_header(&source)?;
        crate::runtime::compiler()
            .compile(&source)
            .map_err(|error| LoadError::Syntax(error.to_string()))?;
        let digest = Sha256::digest(source.as_bytes()).into();
        Ok(Self {
            stem,
            event,
            source,
            header,
            digest,
        })
    }

    /// The file stem, which names the script's command.
    pub fn stem(&self) -> &str {
        &self.stem
    }

    /// The event this file handles because of its name, if any. `Startup`
    /// is an ordinary command; only `OnStartup` runs at start-up.
    pub const fn event(&self) -> Option<ScriptEvent> {
        self.event
    }

    /// The source text, exactly as reviewed.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The header's metadata.
    pub const fn header(&self) -> &Header {
        &self.header
    }
}

/// Why the review gate keeps a script from running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// Nobody has approved the script. Every script, startup hooks
    /// included, starts here.
    #[error("the script has not been reviewed")]
    Unreviewed,
    /// The text changed since its review.
    #[error("the script changed since its review")]
    Changed,
    /// The text changed and now asks for grants its review did not allow.
    #[error("the script asks for grants its review did not allow")]
    GrantsExpanded,
}

/// A review cannot allow a grant the script does not declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the script does not declare the `{0}` grant")]
pub struct UndeclaredGrant(pub Grant);

/// A user's approval of one exact script text, with the grants they allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    digest: [u8; 32],
    grants: BTreeSet<Grant>,
}

impl Approval {
    /// Approves exactly this text. The grants must be among those it
    /// declares; leaving some out runs the script without them.
    pub fn new(script: &Script, grants: BTreeSet<Grant>) -> Result<Self, UndeclaredGrant> {
        if let Some(&grant) = grants.difference(&script.header.grants).next() {
            return Err(UndeclaredGrant(grant));
        }
        Ok(Self {
            digest: script.digest,
            grants,
        })
    }

    /// The grants this approval lets `script` use, or why it may not run.
    pub fn check(&self, script: &Script) -> Result<&BTreeSet<Grant>, Refusal> {
        if self.digest == script.digest {
            Ok(&self.grants)
        } else if script.header.grants.is_subset(&self.grants) {
            Err(Refusal::Changed)
        } else {
            Err(Refusal::GrantsExpanded)
        }
    }
}

/// Reads the leading block of blank and `--` comment lines; the first other
/// line ends it. Tags are case-insensitive, as upstream.
fn parse_header(source: &str) -> Result<Header, LoadError> {
    let mut header = Header::default();
    let mut description = Vec::new();
    for (number, line) in lines(source).enumerate() {
        let line = line.trim_start();
        if line.is_empty() {
            continue;
        }
        let Some(comment) = line.strip_prefix("--") else {
            break;
        };
        let Some((tag, value)) = header_tag(comment) else {
            continue;
        };
        match tag.to_ascii_lowercase().as_str() {
            "@name" if header.name.is_none() && !value.is_empty() => {
                header.name = Some(value.to_owned());
            }
            "@description" => description.push(value),
            "@grant" => {
                let names = value.split(|c: char| c == ',' || c.is_ascii_whitespace());
                for name in names.filter(|name| !name.is_empty()) {
                    let grant = Grant::from_name(name).ok_or_else(|| LoadError::UnknownGrant {
                        line: number + 1,
                        name: name.to_owned(),
                    })?;
                    header.grants.insert(grant);
                }
            }
            _ => {}
        }
    }
    let description = description.join("\n");
    let description = description.trim();
    header.description = (!description.is_empty()).then(|| description.to_owned());
    Ok(header)
}

/// Lines as Luau's lexer ends a `--` comment: at `\n`, `\r\n` or a bare `\r`.
fn lines(source: &str) -> impl Iterator<Item = &str> {
    source
        .split('\n')
        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
}

/// Splits `@word value` out of a comment's text after its first two dashes,
/// as upstream's `^\s*/{2,}\s*(@\w+)(.*)$` does.
fn header_tag(comment: &str) -> Option<(&str, &str)> {
    let text = comment.trim_start_matches('-').trim_start();
    let word = text.strip_prefix('@')?;
    let end = word
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(word.len());
    (end > 0).then(|| (&text[..=end], word[end..].trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants(list: &[Grant]) -> BTreeSet<Grant> {
        list.iter().copied().collect()
    }

    #[test]
    fn the_header_is_the_leading_comment_block_with_case_insensitive_tags() {
        let script = Script::new(
            "Volume",
            "\n-- @Name Volume up\n--- @name ignored\n-- @description Raises\n--@DESCRIPTION the volume.\n\
             -- plain comment\n-- @grant config,message  command\n-- @shortcutkey F1\n\
             local x = 1\n-- @grant nonsense\n",
        )
        .unwrap();
        assert_eq!(
            script.header(),
            &Header {
                name: Some("Volume up".to_owned()),
                description: Some("Raises\nthe volume.".to_owned()),
                grants: grants(&Grant::ALL),
            }
        );
        assert_eq!(script.event(), None);
        assert_eq!(script.stem(), "Volume");
        assert!(script.source().ends_with("nonsense\n"));
    }

    #[test]
    fn a_byte_order_mark_is_not_part_of_the_reviewed_text() {
        let marked = Script::new("Marked", "\u{feff}-- @grant config\nlocal x = 1\n").unwrap();
        let plain = Script::new("Marked", "-- @grant config\nlocal x = 1\n").unwrap();
        assert_eq!(marked, plain);
        assert_eq!(marked.header().grants, grants(&[Grant::Config]));
    }

    #[test]
    fn the_header_ends_where_luau_ends_a_comment() {
        // A bare `\r` ends a Luau comment: the call after it runs, so the
        // header ends there and the grant below it is not declared.
        let source = "-- @name Safe\rnv.Command.NextPage:Execute()\n-- @grant command\n";
        let script = Script::new("Safe", source).unwrap();
        assert_eq!(script.header().name.as_deref(), Some("Safe"));
        assert!(script.header().grants.is_empty());
        let tabbed = "-- @grant config,\tcommand\r\n-- @grant\tmessage\r\nlocal x = 1\r\n";
        let script = Script::new("Tabbed", tabbed).unwrap();
        assert_eq!(script.header().grants, grants(&Grant::ALL));
    }

    #[test]
    fn a_nul_character_refuses_the_script() {
        for source in [
            "\0local x = 1",
            "local x = 1\0nv.Command.NextPage:Execute()",
        ] {
            let Err(LoadError::Syntax(message)) = Script::new("Nul", source) else {
                panic!("{source:?} must be refused");
            };
            assert!(message.contains("NUL"), "{message}");
        }
    }

    #[test]
    fn a_script_without_a_header_asks_for_nothing() {
        let script = Script::new("Plain", "local x = 1 -- @grant config\n").unwrap();
        assert_eq!(script.header(), &Header::default());
        assert_eq!(header_tag(" @ spaced"), None);
        assert_eq!(header_tag("-- @_x y "), Some(("@_x", "y")));
    }

    #[test]
    fn event_scripts_are_named_after_their_event_and_startup_is_a_command() {
        for event in ScriptEvent::ALL {
            assert_eq!(Script::new(event.stem(), "").unwrap().event(), Some(event));
            assert_eq!(Trigger::Event(event).stem(), event.stem());
        }
        assert_eq!(Script::new("Startup", "").unwrap().event(), None);
        assert_eq!(Trigger::Command("Startup".to_owned()).stem(), "Startup");
    }

    #[test]
    fn a_file_that_cannot_be_a_script_command_is_rejected() {
        for stem in ["", "a:2", "a/b", "OnPageChanged:1", " ."] {
            assert_eq!(
                Script::new(stem, ""),
                Err(LoadError::InvalidStem(stem.to_owned())),
                "{stem:?}"
            );
        }
        assert_eq!(
            Script::new("Big", " ".repeat(MAX_SOURCE_BYTES + 1)),
            Err(LoadError::TooLarge(MAX_SOURCE_BYTES + 1))
        );
        assert_eq!(
            Script::new("Bad", "-- @grant config\n-- @grant files\n"),
            Err(LoadError::UnknownGrant {
                line: 2,
                name: "files".to_owned()
            })
        );
        let Err(LoadError::Syntax(message)) = Script::new("Broken", "if then") else {
            panic!("a syntax error must refuse the script");
        };
        assert!(message.contains("syntax error"), "{message}");
    }

    #[test]
    fn grants_have_stable_spellings() {
        for grant in Grant::ALL {
            assert_eq!(Grant::from_name(grant.name()), Some(grant));
            assert_eq!(grant.to_string(), grant.name());
        }
        assert_eq!(Grant::from_name("Config"), None);
    }

    #[test]
    fn an_approval_covers_one_text_and_at_most_its_declared_grants() {
        let script = Script::new("Toggle", "-- @grant config\nlocal x = 1\n").unwrap();
        assert_eq!(
            Approval::new(&script, grants(&[Grant::Command])),
            Err(UndeclaredGrant(Grant::Command))
        );
        assert_eq!(
            UndeclaredGrant(Grant::Command).to_string(),
            "the script does not declare the `command` grant"
        );
        let approval = Approval::new(&script, grants(&[Grant::Config])).unwrap();
        assert_eq!(approval.check(&script), Ok(&grants(&[Grant::Config])));
        let edited = Script::new("Toggle", "-- @grant config\nlocal x = 2\n").unwrap();
        assert_eq!(approval.check(&edited), Err(Refusal::Changed));
        let wider = Script::new("Toggle", "-- @grant config, command\nlocal x = 1\n").unwrap();
        assert_eq!(approval.check(&wider), Err(Refusal::GrantsExpanded));
        let narrower = Approval::new(&wider, BTreeSet::new()).unwrap();
        assert_eq!(narrower.check(&wider), Ok(&BTreeSet::new()));
    }
}
