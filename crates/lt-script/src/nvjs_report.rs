//! Report-only import of NeeView 46.3 `.nvjs` scripts.
//!
//! Leafturn runs no JavaScript. The importer keeps each script file where it
//! found it, unchanged, and reports what porting it to Luau takes: what runs
//! it, each line that uses NeeView's script surface, the `nv` member that
//! replaces it, and the grants the port declares. Nothing here evaluates the
//! source: a tokenizer skips strings, comments, regular expressions and
//! template text, and the members found are matched against the catalogue
//! of `NeeView/Script/CommandHost.cs`, `BookAccessor.cs`, `PageAccessor.cs`,
//! `ViewPageAccessor.cs`, `CommandAccessor.cs` and `JavascriptEngine.cs`
//! (MIT, commit 686a433).

use std::collections::BTreeSet;
use std::fmt;

use lt_command::ScriptEvent;

use crate::command::{Target, target};
use crate::metadata::script_event;
use crate::{Grant, Trigger};

/// What porting one `.nvjs` file to Luau takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The file's path in the profile, as found. The file stays there.
    pub path: String,
    /// What runs the script: the event its name reserves, or its command.
    pub trigger: Trigger,
    /// Uses of NeeView's script surface, in source order.
    pub findings: Vec<Finding>,
}

/// One use of NeeView's script surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// One-based source line.
    pub line: usize,
    /// The member as written, such as `nv.Config.View.BaseScale`.
    pub member: String,
    /// The `nv` member a Luau port uses instead, if the runtime has one.
    pub replacement: Option<String>,
    /// The grant the replacement needs.
    pub grant: Option<Grant>,
    /// What changes in the port, or why there is no replacement yet.
    pub note: Option<String>,
}

impl Report {
    /// Reports on the decoded text of the script at `path`, a profile path
    /// with `/` or `\` separators. The file name names the trigger.
    pub fn new(path: impl Into<String>, source: &str) -> Self {
        Self::analyze(path.into(), source, Spelling::Source)
    }

    /// Reports normalized members for a profile path with `/` separators.
    /// Comments, whitespace and computed index expressions stay in the
    /// source. A computed index appears as an ellipsis in the guidance.
    pub fn for_import(path: impl Into<String>, source: &str) -> Self {
        Self::analyze(path.into(), source, Spelling::Guidance)
    }

    fn analyze(path: String, source: &str, spelling: Spelling) -> Self {
        let file = match spelling {
            Spelling::Source => path.rsplit_once(['/', '\\']),
            Spelling::Guidance => path.rsplit_once('/'),
        }
        .map_or(path.as_str(), |(_, file)| file);
        let stem = match file.len().checked_sub(EXTENSION.len()) {
            Some(cut)
                if file.is_char_boundary(cut) && file[cut..].eq_ignore_ascii_case(EXTENSION) =>
            {
                &file[..cut]
            }
            _ => file,
        };
        let trigger = ScriptEvent::ALL
            .into_iter()
            .find(|event| event.stem() == stem)
            .map_or_else(|| Trigger::Command(stem.to_owned()), Trigger::Event);
        let findings = findings(source, &lex(source), spelling);
        Self {
            path,
            trigger,
            findings,
        }
    }

    /// Whether this file needs a new stem before a Luau port can load it.
    pub fn needs_rename(&self) -> bool {
        script_event(self.trigger.stem()).is_err()
    }

    /// The grants a port declares: those its replacements need.
    pub fn grants(&self) -> BTreeSet<Grant> {
        self.findings
            .iter()
            .filter(|finding| finding.replacement.is_some())
            .filter_map(|finding| finding.grant)
            .collect()
    }

    /// Whether every use has a replacement. A script with a use that has
    /// none needs a decision before a port can behave the same.
    pub fn portable(&self) -> bool {
        self.findings
            .iter()
            .all(|finding| finding.replacement.is_some())
    }

    /// How a port of this script runs.
    pub fn guide(&self) -> &'static str {
        match &self.trigger {
            Trigger::Event(ScriptEvent::Startup) => {
                "OnStartup runs once after Leafturn starts. Port it to OnStartup.luau. Like every \
                 script, the port stays disabled until you review it."
            }
            Trigger::Event(ScriptEvent::BookLoaded) => {
                "OnBookLoaded runs after a book opens, and nv.Book is the new book. Port it to \
                 OnBookLoaded.luau. Commands it queues run after it ends."
            }
            Trigger::Event(ScriptEvent::PageChanged) => {
                "OnPageChanged runs after the pages on screen change; read them from \
                 nv.Book.ViewPages, starting at 1. Port it to OnPageChanged.luau. Commands it \
                 queues run after it ends, and a page change they cause does not run it again."
            }
            Trigger::Event(ScriptEvent::PageEnd) => {
                "OnPageEnd runs when a turn goes past either end of the book, with the direction \
                 in nv.Args[1]. Port it to OnPageEnd.luau."
            }
            Trigger::Event(ScriptEvent::WindowStateChanged) => {
                "OnWindowStateChanged runs after the window's state changes. Port it to \
                 OnWindowStateChanged.luau."
            }
            Trigger::Command(stem) if stem == "Startup" => {
                "Startup is NeeView's example for its --script option, not the OnStartup event: \
                 it runs as the Script_Startup command. Port it to Startup.luau to keep a \
                 command, or to OnStartup.luau to run it at start-up."
            }
            Trigger::Command(_) => {
                "This script runs as its Script_<name> command from a binding. Port it to \
                 <name>.luau beside the original."
            }
        }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let trigger = match &self.trigger {
            Trigger::Event(event) => format!("the {} event", event.stem()),
            Trigger::Command(stem) => format!("the Script_{stem} command"),
        };
        writeln!(formatter, "{}: run by {trigger}", self.path)?;
        for finding in &self.findings {
            write!(formatter, "  line {}: {}", finding.line, finding.member)?;
            match &finding.replacement {
                Some(replacement) => write!(formatter, " -> {replacement}")?,
                None => write!(formatter, " -> no replacement")?,
            }
            if let Some(grant) = finding.grant {
                write!(formatter, " [{grant}]")?;
            }
            if let Some(note) = &finding.note {
                write!(formatter, " ({note})")?;
            }
            writeln!(formatter)?;
        }
        let grants: Vec<_> = self.grants().iter().map(|grant| grant.name()).collect();
        if !grants.is_empty() {
            writeln!(formatter, "  grants for a port: {}", grants.join(", "))?;
        }
        if !self.portable() {
            writeln!(
                formatter,
                "  needs a decision before a port behaves the same"
            )?;
        }
        writeln!(formatter, "  {}", self.guide())
    }
}

const EXTENSION: &str = ".nvjs";

/// Members of a NeeView object that a port cannot use yet.
const NOT_YET: &str = "not available to Luau scripts yet";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Name,
    Text,
    Number,
    Punct,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Token {
    kind: Kind,
    start: usize,
    end: usize,
    line: usize,
}

/// Punctuators of two or more characters, longest first.
const PUNCTUATORS: [&str; 33] = [
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=",
    "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
    "**", "<<", ">>",
];

const ASSIGNMENTS: [&str; 16] = [
    "=", "+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "|=", "^=", "&&=", "||=",
    "??=",
];

/// Words after which `/` starts a regular expression rather than a division.
const OPERATOR_WORDS: [&str; 14] = [
    "return",
    "typeof",
    "instanceof",
    "in",
    "of",
    "new",
    "delete",
    "void",
    "throw",
    "case",
    "do",
    "else",
    "yield",
    "await",
];

/// Splits JavaScript source into the tokens the member scan needs. String
/// tokens span their contents; regular expressions and template text are
/// `Other`, while a template's `${...}` code is tokenized.
fn lex(source: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    // Brace depth inside each open `${`, innermost last.
    let mut templates: Vec<usize> = Vec::new();
    let mut line = 1;
    let mut at = 0;
    while let Some(c) = source[at..].chars().next() {
        let rest = &source[at..];
        let start = at;
        let (kind, end, span) = if c == '\n' || c == '\r' {
            line += 1;
            at += if rest.starts_with("\r\n") { 2 } else { 1 };
            continue;
        } else if c.is_whitespace() || c == '\u{feff}' {
            at += c.len_utf8();
            continue;
        } else if rest.starts_with("//") {
            at += rest.find(['\n', '\r']).unwrap_or(rest.len());
            continue;
        } else if let Some(body) = rest.strip_prefix("/*") {
            let end = body
                .find("*/")
                .map_or(source.len(), |close| at + 2 + close + 2);
            line += line_breaks(&source[at..end]);
            at = end;
            continue;
        } else if c == '"' || c == '\'' {
            let (inner, end) = string_end(source, at + 1, c);
            (Kind::Text, end, (at + 1, inner))
        } else if c == '`' {
            let end = template_end(source, at + 1, &mut templates);
            (Kind::Other, end, (start, end))
        } else if c == '}' && templates.last() == Some(&0) {
            templates.pop();
            let end = template_end(source, at + 1, &mut templates);
            (Kind::Other, end, (start, end))
        } else if c == '/' && regex_allowed(source, tokens.last()) {
            let end = regex_end(source, at + 1);
            (Kind::Other, end, (start, end))
        } else if c.is_ascii_digit()
            || (c == '.' && rest[1..].starts_with(|next: char| next.is_ascii_digit()))
        {
            let end = number_end(source, at);
            (Kind::Number, end, (start, end))
        } else if c.is_alphabetic() || c == '$' || c == '_' {
            let end = rest
                .find(|c: char| {
                    !(c.is_alphanumeric() || matches!(c, '$' | '_' | '\u{200c}' | '\u{200d}'))
                })
                .map_or(source.len(), |length| at + length);
            (Kind::Name, end, (start, end))
        } else {
            let length = PUNCTUATORS
                .iter()
                .find(|punctuator| rest.starts_with(**punctuator))
                .map_or(c.len_utf8(), |punctuator| punctuator.len());
            match (c, templates.last_mut()) {
                ('{', Some(depth)) => *depth += 1,
                ('}', Some(depth)) => *depth -= 1,
                _ => {}
            }
            (Kind::Punct, at + length, (start, at + length))
        };
        tokens.push(Token {
            kind,
            start: span.0,
            end: span.1,
            line,
        });
        line += line_breaks(&source[start..end]);
        at = end;
    }
    tokens
}

/// The end of a string's contents and of the literal. A string that meets
/// a line end is unterminated, as JavaScript reads it.
fn string_end(source: &str, from: usize, quote: char) -> (usize, usize) {
    let mut chars = source[from..].char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        match c {
            // A backslash before a line end continues the string, and a
            // Windows line end is two characters.
            '\\' => {
                if let Some((_, '\r')) = chars.next() {
                    chars.next_if(|&(_, next)| next == '\n');
                }
            }
            '\n' | '\r' => return (from + offset, from + offset),
            c if c == quote => return (from + offset, from + offset + 1),
            _ => {}
        }
    }
    (source.len(), source.len())
}

/// The end of template text: after its closing backtick, or after a `${`,
/// whose depth then goes on `templates`.
fn template_end(source: &str, from: usize, templates: &mut Vec<usize>) -> usize {
    let mut chars = source[from..].char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '`' => return from + offset + 1,
            '$' if chars.next_if(|&(_, next)| next == '{').is_some() => {
                templates.push(0);
                return from + offset + 2;
            }
            _ => {}
        }
    }
    source.len()
}

fn regex_allowed(source: &str, previous: Option<&Token>) -> bool {
    let Some(previous) = previous else {
        return true;
    };
    let text = &source[previous.start..previous.end];
    match previous.kind {
        Kind::Name => OPERATOR_WORDS.contains(&text),
        Kind::Text | Kind::Number | Kind::Other => false,
        Kind::Punct => !matches!(text, ")" | "]" | "}" | "++" | "--"),
    }
}

/// The end of a regular expression literal and its flags.
fn regex_end(source: &str, from: usize) -> usize {
    let mut class = false;
    let mut chars = source[from..].char_indices();
    while let Some((offset, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '[' => class = true,
            ']' => class = false,
            '/' if !class => {
                let flags = from + offset + 1;
                return source[flags..]
                    .find(|c: char| !c.is_alphanumeric())
                    .map_or(source.len(), |length| flags + length);
            }
            '\n' | '\r' => return from + offset,
            _ => {}
        }
    }
    source.len()
}

/// Line ends in `text`: `\n`, `\r\n` or a bare `\r`, each counted once.
fn line_breaks(text: &str) -> usize {
    let bare = text
        .match_indices('\r')
        .filter(|&(at, _)| !text[at + 1..].starts_with('\n'))
        .count();
    text.matches('\n').count() + bare
}

fn number_end(source: &str, from: usize) -> usize {
    let decimal = !source[from..].starts_with(['0'])
        || !source[from + 1..].starts_with(['x', 'X', 'b', 'B', 'o', 'O']);
    let mut previous = '\0';
    for (offset, c) in source[from..].char_indices() {
        let exponent_sign = decimal && matches!(c, '+' | '-') && matches!(previous, 'e' | 'E');
        if !(c.is_ascii_alphanumeric() || c == '.' || c == '_' || exponent_sign) {
            return from + offset;
        }
        previous = c;
    }
    source.len()
}

/// How the end of a member chain is used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Read,
    Write,
    Call,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Segment<'a> {
    /// `.Name` or `?.Name`.
    Name(&'a str),
    /// `["Name"]`.
    Quoted(&'a str),
    /// `[expression]`, as written in the source report.
    Index(&'a str),
}

impl<'a> Segment<'a> {
    fn name(&self) -> Option<&'a str> {
        match self {
            Self::Name(name) | Self::Quoted(name) => Some(name),
            Self::Index(_) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Spelling {
    Source,
    Guidance,
}

fn identifier(name: &str) -> bool {
    name.starts_with(|ch: char| ch.is_alphabetic() || matches!(ch, '_' | '$'))
        && name
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$' | '\u{200c}' | '\u{200d}'))
}

fn member_guidance(root: &str, segments: &[Segment<'_>], known_command: bool) -> String {
    use fmt::Write as _;

    let mut member = root.to_owned();
    let command = root == "nv" && segments.first().and_then(Segment::name) == Some("Command");
    for (position, segment) in segments.iter().enumerate() {
        let command_key = command && position == 1;
        match segment {
            Segment::Name(name) => write!(member, ".{name}"),
            Segment::Quoted(_) if command_key && !known_command => write!(member, "[\"…\"]"),
            Segment::Quoted(name) if identifier(name) => {
                write!(member, ".{name}")
            }
            Segment::Quoted(name) if command_key => {
                if let Some((base, suffix)) = name.split_once(':')
                    && let Ok(number) = suffix.trim_ascii().parse::<i32>()
                {
                    write!(member, "[\"{base}:{number}\"]")
                } else {
                    write!(member, "[{name:?}]")
                }
            }
            Segment::Quoted(_) => write!(member, "[\"…\"]"),
            Segment::Index(index) => write!(member, "[{index}]"),
        }
        .expect("writing to a String succeeds");
    }
    member
}

/// What the catalogue makes of a chain's leading segments.
struct Port {
    consumed: usize,
    replacement: Option<String>,
    grant: Option<Grant>,
    note: Option<String>,
    // A registry key can be displayed. A script name is private source data.
    known_command: bool,
}

impl Port {
    fn same(consumed: usize, replacement: String, grant: Option<Grant>) -> Self {
        Self {
            consumed,
            replacement: Some(replacement),
            grant,
            note: None,
            known_command: false,
        }
    }

    fn noted(consumed: usize, replacement: String, note: &str) -> Self {
        Self {
            consumed,
            replacement: Some(replacement),
            grant: None,
            note: Some(note.to_owned()),
            known_command: false,
        }
    }

    fn missing(consumed: usize, note: impl Into<String>) -> Self {
        Self {
            consumed,
            replacement: None,
            grant: None,
            note: Some(note.into()),
            known_command: false,
        }
    }
}

fn findings(source: &str, tokens: &[Token], spelling: Spelling) -> Vec<Finding> {
    let text = |token: &Token| &source[token.start..token.end];
    let punct = |index: usize, wanted: &[&str]| {
        tokens
            .get(index)
            .is_some_and(|token| token.kind == Kind::Punct && wanted.contains(&text(token)))
    };
    let closing = closing_brackets(source, tokens);
    let mut findings = Vec::new();
    let mut at = 0;
    while let Some(token) = tokens.get(at) {
        let member_access = at > 0 && punct(at - 1, &[".", "?."]);
        if token.kind != Kind::Name || member_access {
            at += 1;
            continue;
        }
        let root = text(token);
        if matches!(root, "log" | "sleep" | "system" | "include") && punct(at + 1, &["("]) {
            findings.push(engine_global(root, token.line));
            at += 1;
            continue;
        }
        if !matches!(root, "nv" | "System") {
            at += 1;
            continue;
        }
        let mut segments = Vec::new();
        // For the root and each segment: where its text ends, and the token
        // after it.
        let mut ends = vec![token.end];
        let mut resume = vec![at + 1];
        let mut next = at + 1;
        loop {
            if punct(next, &[".", "?."])
                && tokens
                    .get(next + 1)
                    .is_some_and(|name| name.kind == Kind::Name)
            {
                segments.push(Segment::Name(text(&tokens[next + 1])));
                ends.push(tokens[next + 1].end);
                next += 2;
                resume.push(next);
            } else {
                let optional = spelling == Spelling::Guidance && punct(next, &["?."]);
                let open = next + usize::from(optional);
                if !punct(open, &["["]) {
                    break;
                }
                let Some(close) = closing[open] else {
                    break;
                };
                let segment = match &tokens[open + 1..close] {
                    [only] if only.kind == Kind::Text => Segment::Quoted(text(only)),
                    _ if spelling == Spelling::Source => {
                        Segment::Index(source[tokens[open].end..tokens[close].start].trim())
                    }
                    [only]
                        if only.kind == Kind::Number
                            && text(only).bytes().all(|byte| byte.is_ascii_digit()) =>
                    {
                        Segment::Index(text(only))
                    }
                    _ => Segment::Index("…"),
                };
                segments.push(segment);
                ends.push(tokens[close].end);
                next = close + 1;
                resume.push(next);
            }
        }
        let access = if punct(next, &["("]) {
            Access::Call
        } else if punct(next, &ASSIGNMENTS)
            || punct(next, &["++", "--"])
            || (at > 0 && punct(at - 1, &["++", "--"]))
        {
            Access::Write
        } else {
            Access::Read
        };
        let port = if root == "nv" {
            nv(&segments, access, spelling)
        } else {
            clr(&segments)
        };
        findings.push(Finding {
            line: token.line,
            member: match spelling {
                Spelling::Source => source[token.start..ends[port.consumed]].to_owned(),
                Spelling::Guidance => {
                    member_guidance(root, &segments[..port.consumed], port.known_command)
                }
            },
            replacement: port.replacement,
            grant: port.grant,
            note: port.note,
        });
        // The source report copies the consumed slice, including its indices.
        // Guidance can scan inside it because computed indices use a fixed label.
        at = match spelling {
            Spelling::Source => resume[port.consumed],
            Spelling::Guidance => at + 1,
        };
    }
    findings
}

/// The `]` closing each `[`, by token position, matched in one pass.
fn closing_brackets(source: &str, tokens: &[Token]) -> Vec<Option<usize>> {
    let mut closing = vec![None; tokens.len()];
    let mut open = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != Kind::Punct {
            continue;
        }
        match &source[token.start..token.end] {
            "[" => open.push(index),
            "]" => {
                if let Some(start) = open.pop() {
                    closing[start] = Some(index);
                }
            }
            _ => {}
        }
    }
    closing
}

fn engine_global(name: &str, line: usize) -> Finding {
    let note = match name {
        "log" => {
            "the script console is not available; nv.ShowMessage can show a value while porting"
        }
        "sleep" => "a callback runs to completion within its time limit and cannot wait",
        "system" => "starting programs needs a process grant this runtime does not offer",
        _ => "a reviewed script is one file; copy the included source into the port",
    };
    Finding {
        line,
        member: name.to_owned(),
        replacement: None,
        grant: None,
        note: Some(note.to_owned()),
    }
}

fn clr(segments: &[Segment]) -> Port {
    let names: Vec<_> = segments.iter().map_while(Segment::name).collect();
    if names.starts_with(&["IO", "File", "Exists"]) {
        Port::missing(
            3,
            "needs the scoped file-exists check, which this runtime does not offer yet",
        )
    } else {
        Port::missing(names.len(), "CLR access is not available")
    }
}

/// The access that applies to a member: a chain that goes past it reads it.
fn effective(access: Access, consumed: usize, segments: &[Segment]) -> Access {
    if consumed == segments.len() {
        access
    } else {
        Access::Read
    }
}

fn nv(segments: &[Segment], access: Access, spelling: Spelling) -> Port {
    let Some(member) = segments.first().and_then(Segment::name) else {
        return Port::same(0, "nv".to_owned(), None);
    };
    let rest = &segments[1..];
    match member {
        "Book" => book(rest, access),
        "Config" => config(rest, access, spelling),
        "Command" => command(rest, access, spelling),
        "Args" => list("nv.Args", rest, 1, &[]),
        "ShowMessage" | "ShowToast" => Port::same(1, format!("nv.{member}"), Some(Grant::Message)),
        "ShowDialog" | "ShowInputDialog" | "OpenFileDialog" | "OpenFolderDialog" => Port::missing(
            1,
            "dialogs wait for the user, which a callback cannot do; nv.ShowMessage can say it",
        ),
        "CopyFile" | "MoveFile" | "DeleteFile" => Port::missing(
            1,
            "file operations need a files grant this runtime does not offer",
        ),
        "Bookshelf"
        | "PageList"
        | "Bookmark"
        | "Playlist"
        | "History"
        | "Information"
        | "Effect"
        | "Navigator"
        | "MainView"
        | "Window"
        | "ImageEffect"
        | "ExternalAppCollection"
        | "DestinationFolderCollection"
        | "SusiePluginCollection" => {
            Port::missing(1, "panel and collection accessors arrive with their panels")
        }
        "Environment" | "CurrentCommand" | "ScriptPath" | "Values" => Port::missing(1, NOT_YET),
        "Pagemark" => Port::missing(1, "obsolete since NeeView 39, which raises an error for it"),
        _ => Port::missing(1, "not a NeeView 46.3 script member"),
    }
}

fn book(segments: &[Segment], access: Access) -> Port {
    let Some(member) = segments.first().and_then(Segment::name) else {
        return Port::same(1, "nv.Book".to_owned(), None);
    };
    let path = format!("nv.Book.{member}");
    match member {
        "Path" | "IsMedia" | "IsNew" | "IsBookmarked"
            if effective(access, 1, segments) == Access::Write =>
        {
            Port::missing(2, "read-only here; queue a command to change the book")
        }
        "Path" | "IsMedia" | "IsNew" | "IsBookmarked" => Port::same(2, path, None),
        "Pages" => list(&path, &segments[1..], 2, &[]),
        "ViewPages" => list(&path, &segments[1..], 2, &["Width", "Height"]),
        "Page" | "ViewPage" => Port::noted(
            2,
            format!("{path}s[index + 1]"),
            "obsolete since NeeView 38, which raises an error for it",
        ),
        "PageSize" => Port::noted(2, "#nv.Book.Pages".to_owned(), "obsolete since NeeView 38"),
        "ViewPageSize" => Port::noted(
            2,
            "#nv.Book.ViewPages".to_owned(),
            "obsolete since NeeView 38",
        ),
        "Size" | "LastWriteTime" | "CreationTime" | "Config" | "Wait" => Port::missing(2, NOT_YET),
        _ => Port::missing(2, "not a NeeView 46.3 book member"),
    }
}

/// `nv.Args`, `nv.Book.Pages` or `nv.Book.ViewPages` at `consumed`
/// segments: positions move up by one, and `.length` becomes `#`.
fn list(path: &str, segments: &[Segment], consumed: usize, extra: &[&str]) -> Port {
    match segments {
        [Segment::Name("length") | Segment::Quoted("length"), ..] => {
            Port::same(consumed + 1, format!("#{path}"), None)
        }
        [Segment::Index(index), rest @ ..] => {
            let next = index
                .parse::<usize>()
                .ok()
                .and_then(|index| index.checked_add(1));
            let position = next.map_or_else(|| format!("{index} + 1"), |next| next.to_string());
            let item = format!("{path}[{position}]");
            let note = "Luau lists start at 1";
            match rest.first().and_then(Segment::name) {
                Some(member)
                    if ["Index", "Path", "RawPath", "Size", "IsBook"].contains(&member)
                        || extra.contains(&member) =>
                {
                    Port::noted(consumed + 2, format!("{item}.{member}"), note)
                }
                Some(member) if member.starts_with(|c: char| c.is_ascii_uppercase()) => {
                    Port::missing(consumed + 2, NOT_YET)
                }
                _ => Port::noted(consumed + 1, item, note),
            }
        }
        _ => Port::same(consumed, path.to_owned(), None),
    }
}

fn config(segments: &[Segment], access: Access, spelling: Spelling) -> Port {
    // Settings use PascalCase. A lower-case tail can be a JavaScript
    // member of the value, such as `split`.
    let path: Vec<_> = segments
        .iter()
        .map_while(|segment| {
            segment.name().filter(|name| {
                name.starts_with(|c: char| c.is_ascii_uppercase())
                    && (spelling == Spelling::Source
                        || name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
            })
        })
        .collect();
    let consumed = 1 + path.len();
    let tail = &segments[path.len()..];
    let reads_value_member = path.len() >= 2
        && access != Access::Write
        && matches!(tail, [Segment::Name(member)] if member.starts_with(|c: char| c.is_ascii_lowercase()));
    if spelling == Spelling::Guidance && !tail.is_empty() && !reads_value_member {
        let mut port = Port::missing(
            consumed + 1,
            "identify a static PascalCase config path before porting this access",
        );
        port.grant = (access == Access::Write).then_some(Grant::Config);
        return port;
    }
    let replacement = ["nv.Config"]
        .into_iter()
        .chain(path.iter().copied())
        .collect::<Vec<_>>()
        .join(".");
    let written = effective(access, path.len(), segments) == Access::Write;
    Port::same(consumed, replacement, written.then_some(Grant::Config))
}

fn command(segments: &[Segment], access: Access, spelling: Spelling) -> Port {
    let (path, action, known_command) = match segments.first() {
        None => return Port::same(1, "nv.Command".to_owned(), None),
        Some(&Segment::Index(expression)) => (
            format!("nv.Command[{expression}]"),
            "a computed name, which must be a Leafturn ID or a NeeView 46.3 command".to_owned(),
            false,
        ),
        Some(&Segment::Name(name) | &Segment::Quoted(name)) => {
            let id = match target(name) {
                None => return Port::missing(2, "not a NeeView 46.3 command"),
                Some(Target::Unavailable(reason)) => {
                    let note = match spelling {
                        Spelling::Source => format!("`{name}` {reason}"),
                        Spelling::Guidance => format!("this command {reason}"),
                    };
                    let mut port = Port::missing(segments.len().min(2) + 1, note);
                    port.known_command = !name.starts_with("Script_");
                    return port;
                }
                Some(Target::Action { id, .. }) => id,
            };
            // A zero clone suffix resolves to the base command.
            let name = if spelling == Spelling::Guidance {
                name.split_once(':').map_or(name, |(base, _)| base)
            } else {
                name
            };
            let identifier = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            let path = if identifier {
                format!("nv.Command.{name}")
            } else {
                format!("nv.Command[{name:?}]")
            };
            (path, format!("Leafturn command {id}"), true)
        }
    };
    let mut port = match segments.get(1).map(Segment::name) {
        None => Port::noted(2, path, &action),
        Some(Some("Execute")) if effective(access, 2, segments) == Access::Call => Port {
            consumed: 3,
            replacement: Some(format!("{path}:Execute()")),
            grant: Some(Grant::Command),
            note: Some(format!(
                "{action}; it runs after the script ends, in order, and Execute returns nothing"
            )),
            known_command,
        },
        Some(Some("Patch")) => Port::missing(
            3,
            "Port Patch by passing the accepted scalar or complete parameter table to :Execute(...). The SDK definitions list each command's supported parameters.",
        ),
        Some(Some("Parameter")) => Port::missing(
            3,
            "command parameters live with the bindings; scripts cannot change them yet",
        ),
        Some(Some("ShortCutKey" | "MouseGesture" | "TouchGesture" | "IsShowMessage")) => {
            Port::missing(
                3,
                "bindings change in keymap.toml; scripts cannot change them yet",
            )
        }
        _ => Port::missing(3, NOT_YET),
    };
    port.known_command = known_command;
    port
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<(Kind, &str, usize)> {
        lex(source)
            .iter()
            .map(|token| (token.kind, &source[token.start..token.end], token.line))
            .collect()
    }

    #[test]
    fn strings_comments_regexes_and_template_text_hide_their_contents() {
        let source = "a = \"nv.X\\\" y\" // nv.Y\n/* nv.Z\n */ b = /nv\\/[/]q/g;\n\
                      c = `t ${nv.Book} {}\n` + 'u' / 2";
        assert_eq!(
            kinds(source),
            [
                (Kind::Name, "a", 1),
                (Kind::Punct, "=", 1),
                (Kind::Text, "nv.X\\\" y", 1),
                (Kind::Name, "b", 3),
                (Kind::Punct, "=", 3),
                (Kind::Other, "/nv\\/[/]q/g", 3),
                (Kind::Punct, ";", 3),
                (Kind::Name, "c", 4),
                (Kind::Punct, "=", 4),
                (Kind::Other, "`t ${", 4),
                (Kind::Name, "nv", 4),
                (Kind::Punct, ".", 4),
                (Kind::Name, "Book", 4),
                (Kind::Other, "} {}\n`", 4),
                (Kind::Punct, "+", 5),
                (Kind::Text, "u", 5),
                (Kind::Punct, "/", 5),
                (Kind::Number, "2", 5),
            ]
        );
    }

    #[test]
    fn literals_end_where_javascript_ends_them() {
        let source = "x = 'open\ny + 0x1F + 1e+5 + .5 + 1_000n; return /a/i; (b) / c; \
                      `${ {k: `in${1}`} }` x++ / y \u{feff}\"esc\\\nline\" /* open";
        assert_eq!(
            kinds(source),
            [
                (Kind::Name, "x", 1),
                (Kind::Punct, "=", 1),
                (Kind::Text, "open", 1),
                (Kind::Name, "y", 2),
                (Kind::Punct, "+", 2),
                (Kind::Number, "0x1F", 2),
                (Kind::Punct, "+", 2),
                (Kind::Number, "1e+5", 2),
                (Kind::Punct, "+", 2),
                (Kind::Number, ".5", 2),
                (Kind::Punct, "+", 2),
                (Kind::Number, "1_000n", 2),
                (Kind::Punct, ";", 2),
                (Kind::Name, "return", 2),
                (Kind::Other, "/a/i", 2),
                (Kind::Punct, ";", 2),
                (Kind::Punct, "(", 2),
                (Kind::Name, "b", 2),
                (Kind::Punct, ")", 2),
                (Kind::Punct, "/", 2),
                (Kind::Name, "c", 2),
                (Kind::Punct, ";", 2),
                (Kind::Other, "`${", 2),
                (Kind::Punct, "{", 2),
                (Kind::Name, "k", 2),
                (Kind::Punct, ":", 2),
                (Kind::Other, "`in${", 2),
                (Kind::Number, "1", 2),
                (Kind::Other, "}`", 2),
                (Kind::Punct, "}", 2),
                (Kind::Other, "}`", 2),
                (Kind::Name, "x", 2),
                (Kind::Punct, "++", 2),
                (Kind::Punct, "/", 2),
                (Kind::Name, "y", 2),
                (Kind::Text, "esc\\\nline", 2),
            ]
        );
        assert_eq!(
            kinds("/x\n1"),
            [(Kind::Other, "/x", 1), (Kind::Number, "1", 2)]
        );
        assert_eq!(kinds("/[/"), [(Kind::Other, "/[/", 1)]);
        assert_eq!(kinds("'open"), [(Kind::Text, "open", 1)]);
        assert_eq!(
            kinds("`open ${a"),
            [(Kind::Other, "`open ${", 1), (Kind::Name, "a", 1)]
        );
        assert_eq!(kinds("`\\`"), [(Kind::Other, "`\\`", 1)]);
        assert_eq!(kinds("`open"), [(Kind::Other, "`open", 1)]);
        assert_eq!(kinds("/x/"), [(Kind::Other, "/x/", 1)]);
        assert_eq!(kinds("1.5"), [(Kind::Number, "1.5", 1)]);
        assert_eq!(kinds("a\n// end"), [(Kind::Name, "a", 1)]);
    }

    fn row(finding: &Finding) -> (usize, &str, Option<&str>, Option<Grant>) {
        (
            finding.line,
            finding.member.as_str(),
            finding.replacement.as_deref(),
            finding.grant,
        )
    }

    #[test]
    fn each_member_maps_to_its_replacement_or_says_why_it_has_none() {
        let source = "// @name Every member\n\
            nv.Config.View.BaseScale += 0.1\n\
            var size = nv.Config.ImageCustomSize.Size.split(',')\n\
            nv.Command.NextPage.Execute()\n\
            nv.Command[\"page.next\"].Execute(); ++nv.Config.Slide; nv.Config.Slide--\n\
            nv.Command.FocusMainView.Patch({NeedClosePanels: true}).Execute()\n\
            nv.Command.NextScrollPage.Parameter.Scroll = 0.2\n\
            nv.Command.NextPage.ShortCutKey = \"Left\"\n\
            nv.Command.ToggleMediaPlay.Execute(); nv.Command.ToggleMediaPlay\n\
            nv.Command.Bogus.Execute()\n\
            var c = nv.Command.NextPage; nv.Command\n\
            nv.Command.NextPage.Name\n\
            for (var i = 0; i < nv.Args.length; i++) log(nv.Args[i])\n\
            nv.ShowMessage(\"x\" + nv.Args[0]); nv.ShowToast(\"t\")\n\
            nv.ShowDialog(\"t\")\n\
            nv.MoveFile(a, b)\n\
            nv.Bookshelf.Open()\n\
            nv.Environment.NeeViewPath\n\
            nv.Pagemark\n\
            nv.Nonsense\n\
            var p = nv.Book.ViewPages[0].Path.split('.').pop()\n\
            nv.Book.Pages[n].LastWriteTime; nv.Book.Pages[n].toString()\n\
            nv.Book.ViewPages[1].Width; nv.Book.Pages[2].Width\n\
            nv.Book.Pages.length; nv.Book.ViewPages; nv.Book\n\
            nv.Book.Page(0); nv.Book.ViewPageSize; nv.Book.PageSize\n\
            nv.Book.Path = \"x\"\n\
            nv.Book.IsNew\n\
            nv.Book.Wait()\n\
            nv.Book.Foo\n\
            System.IO.File.Exists(p); System.Diagnostics.Process.Start(\"x\"); System\n\
            sleep(1); system(\"a\", \"b\"); include(\"x.js\"); log\n\
            nv.Args[a[0]]; System[x]; nv.Args[18446744073709551615]; nv.Command[name].Execute()\n\
            nv.Args[nv.Args[0]]; nv.Command[name]\n\
            var host = nv; x.nv.Config; nv[0]; nv.Args[]; nv.Book.Pages[\"x\"]; nv.Command[\n";
        let report = Report::new("Scripts\\Every.NVJS", source);
        assert_eq!(report.trigger, Trigger::Command("Every".to_owned()));
        let rows: Vec<_> = report.findings.iter().map(row).collect();
        let config = Some(Grant::Config);
        let command = Some(Grant::Command);
        let message = Some(Grant::Message);
        assert_eq!(
            rows,
            [
                (
                    2,
                    "nv.Config.View.BaseScale",
                    Some("nv.Config.View.BaseScale"),
                    config
                ),
                (
                    3,
                    "nv.Config.ImageCustomSize.Size",
                    Some("nv.Config.ImageCustomSize.Size"),
                    None
                ),
                (
                    4,
                    "nv.Command.NextPage.Execute",
                    Some("nv.Command.NextPage:Execute()"),
                    command
                ),
                (
                    5,
                    "nv.Command[\"page.next\"].Execute",
                    Some("nv.Command[\"page.next\"]:Execute()"),
                    command
                ),
                (5, "nv.Config.Slide", Some("nv.Config.Slide"), config),
                (5, "nv.Config.Slide", Some("nv.Config.Slide"), config),
                (6, "nv.Command.FocusMainView.Patch", None, None),
                (7, "nv.Command.NextScrollPage.Parameter", None, None),
                (8, "nv.Command.NextPage.ShortCutKey", None, None),
                (9, "nv.Command.ToggleMediaPlay.Execute", None, None),
                (9, "nv.Command.ToggleMediaPlay", None, None),
                (10, "nv.Command.Bogus", None, None),
                (11, "nv.Command.NextPage", Some("nv.Command.NextPage"), None),
                (11, "nv.Command", Some("nv.Command"), None),
                (12, "nv.Command.NextPage.Name", None, None),
                (13, "nv.Args.length", Some("#nv.Args"), None),
                (13, "log", None, None),
                (13, "nv.Args[i]", Some("nv.Args[i + 1]"), None),
                (14, "nv.ShowMessage", Some("nv.ShowMessage"), message),
                (14, "nv.Args[0]", Some("nv.Args[1]"), None),
                (14, "nv.ShowToast", Some("nv.ShowToast"), message),
                (15, "nv.ShowDialog", None, None),
                (16, "nv.MoveFile", None, None),
                (17, "nv.Bookshelf", None, None),
                (18, "nv.Environment", None, None),
                (19, "nv.Pagemark", None, None),
                (20, "nv.Nonsense", None, None),
                (
                    21,
                    "nv.Book.ViewPages[0].Path",
                    Some("nv.Book.ViewPages[1].Path"),
                    None
                ),
                (22, "nv.Book.Pages[n].LastWriteTime", None, None),
                (22, "nv.Book.Pages[n]", Some("nv.Book.Pages[n + 1]"), None),
                (
                    23,
                    "nv.Book.ViewPages[1].Width",
                    Some("nv.Book.ViewPages[2].Width"),
                    None
                ),
                (23, "nv.Book.Pages[2].Width", None, None),
                (24, "nv.Book.Pages.length", Some("#nv.Book.Pages"), None),
                (24, "nv.Book.ViewPages", Some("nv.Book.ViewPages"), None),
                (24, "nv.Book", Some("nv.Book"), None),
                (25, "nv.Book.Page", Some("nv.Book.Pages[index + 1]"), None),
                (25, "nv.Book.ViewPageSize", Some("#nv.Book.ViewPages"), None),
                (25, "nv.Book.PageSize", Some("#nv.Book.Pages"), None),
                (26, "nv.Book.Path", None, None),
                (27, "nv.Book.IsNew", Some("nv.Book.IsNew"), None),
                (28, "nv.Book.Wait", None, None),
                (29, "nv.Book.Foo", None, None),
                (30, "System.IO.File.Exists", None, None),
                (30, "System.Diagnostics.Process.Start", None, None),
                (30, "System", None, None),
                (31, "sleep", None, None),
                (31, "system", None, None),
                (31, "include", None, None),
                (32, "nv.Args[a[0]]", Some("nv.Args[a[0] + 1]"), None),
                (32, "System", None, None),
                (
                    32,
                    "nv.Args[18446744073709551615]",
                    Some("nv.Args[18446744073709551615 + 1]"),
                    None,
                ),
                (
                    32,
                    "nv.Command[name].Execute",
                    Some("nv.Command[name]:Execute()"),
                    command
                ),
                (
                    33,
                    "nv.Args[nv.Args[0]]",
                    Some("nv.Args[nv.Args[0] + 1]"),
                    None
                ),
                (33, "nv.Command[name]", Some("nv.Command[name]"), None),
                (34, "nv", Some("nv"), None),
                (34, "nv", Some("nv"), None),
                (34, "nv.Args[]", Some("nv.Args[ + 1]"), None),
                (34, "nv.Book.Pages", Some("nv.Book.Pages"), None),
                (34, "nv.Command", Some("nv.Command"), None),
            ]
        );
        let note = |line: usize, member: &str| {
            report
                .findings
                .iter()
                .find(|finding| finding.line == line && finding.member == member)
                .and_then(|finding| finding.note.clone())
                .unwrap_or_default()
        };
        assert!(note(4, "nv.Command.NextPage.Execute").contains("page.next"));
        assert!(note(6, "nv.Command.FocusMainView.Patch").contains("Patch"));
        assert!(note(7, "nv.Command.NextScrollPage.Parameter").contains("parameters"));
        assert!(note(8, "nv.Command.NextPage.ShortCutKey").contains("keymap.toml"));
        assert!(note(9, "nv.Command.ToggleMediaPlay").contains("Phase 3"));
        assert!(note(10, "nv.Command.Bogus").contains("not a NeeView 46.3 command"));
        assert!(note(13, "log").contains("console"));
        assert!(note(15, "nv.ShowDialog").contains("dialogs"));
        assert!(note(16, "nv.MoveFile").contains("files grant"));
        assert!(note(17, "nv.Bookshelf").contains("panels"));
        assert!(note(19, "nv.Pagemark").contains("39"));
        assert!(note(20, "nv.Nonsense").contains("not a NeeView 46.3 script member"));
        assert!(note(21, "nv.Book.ViewPages[0].Path").contains("start at 1"));
        assert!(note(25, "nv.Book.Page").contains("obsolete since NeeView 38"));
        assert!(note(26, "nv.Book.Path").contains("read-only"));
        assert!(note(29, "nv.Book.Foo").contains("book member"));
        assert!(note(30, "System.IO.File.Exists").contains("file-exists"));
        assert!(note(30, "System").contains("CLR"));
        assert!(note(31, "sleep").contains("cannot wait"));
        assert!(note(31, "system").contains("process grant"));
        assert!(note(31, "include").contains("one file"));
        assert!(note(32, "nv.Command[name].Execute").contains("computed name"));
        assert!(note(33, "nv.Command[name]").contains("computed name"));
        assert_eq!(report.grants(), Grant::ALL.into_iter().collect());
        assert!(!report.portable());
    }

    #[test]
    fn guidance_resolves_original_keys_and_reports_unportable_config_properties() {
        let report = Report::for_import(
            "Script.nvjs",
            "nv.Command['app.quick-open'].Execute();\n\
             nv.Command['Script_PRIVATE name'].Execute();\n\
             nv.Command['PRIVATE_UNKNOWN'].Execute();\n\
             nv.Command['NextPage: -2'].Execute();\n\
             nv.Config['View.Private path'] = 1;\n\
             nv.Config.View[lookup('PRIVATE_INDEX')]++;\n\
             nv.Config['lowercase'];\n\
             nv.Config.view.BaseScale = 1;\n\
             nv.Config?.[lookup('PRIVATE_OPTIONAL')].BaseScale;\n\
             nv.Config['View']['BaseScale'] += 1;",
        );
        let [
            action,
            script,
            unknown,
            clone,
            quoted,
            computed,
            lowercase,
            dotted,
            optional,
            supported,
        ] = report.findings.as_slice()
        else {
            panic!("expected ten findings");
        };
        assert_eq!(action.member, "nv.Command[\"app.quick-open\"].Execute");
        assert_eq!(
            action.replacement.as_deref(),
            Some("nv.Command[\"app.quick-open\"]:Execute()")
        );
        assert!(
            script
                .note
                .as_deref()
                .unwrap()
                .contains("runs another script")
        );
        assert!(clone.note.as_deref().unwrap().contains("is a clone"));
        assert_eq!(unknown.member, "nv.Command[\"…\"]");
        assert_eq!(clone.member, "nv.Command[\"NextPage:-2\"].Execute");
        for finding in [quoted, computed, lowercase, dotted, optional] {
            assert!(finding.replacement.is_none());
            assert!(finding.note.as_deref().unwrap().contains("config"));
        }
        assert_eq!(quoted.grant, Some(Grant::Config));
        assert_eq!(computed.grant, Some(Grant::Config));
        assert_eq!(lowercase.grant, None);
        assert_eq!(dotted.grant, Some(Grant::Config));
        assert_eq!(optional.member, "nv.Config[…]");
        assert_eq!(
            supported.replacement.as_deref(),
            Some("nv.Config.View.BaseScale")
        );
        assert_eq!(supported.grant, Some(Grant::Config));
        assert!(!report.to_string().contains("PRIVATE"));
    }

    #[test]
    fn guidance_keeps_the_config_path_when_javascript_calls_a_value_method() {
        let report = Report::for_import(
            "IncreaseCustomWidth.nvjs",
            "var size = nv.Config.ImageCustomSize.Size.split(',');",
        );
        assert_eq!(
            report.findings.iter().map(row).collect::<Vec<_>>(),
            [(
                1,
                "nv.Config.ImageCustomSize.Size",
                Some("nv.Config.ImageCustomSize.Size"),
                None
            )]
        );
        assert!(report.portable());
    }

    #[test]
    fn guidance_lists_nested_api_uses_in_source_order_without_index_text() {
        let report = Report::for_import(
            "Script.nvjs",
            "nv.Command[nv.Args[0]].Execute();\n\
             nv.Args[nv.ShowToast('PRIVATE')];\n\
             nv.Args[ /* comment */ 2 ];",
        );
        assert_eq!(
            report.findings.iter().map(row).collect::<Vec<_>>(),
            [
                (
                    1,
                    "nv.Command[…].Execute",
                    Some("nv.Command[…]:Execute()"),
                    Some(Grant::Command)
                ),
                (1, "nv.Args[0]", Some("nv.Args[1]"), None),
                (2, "nv.Args[…]", Some("nv.Args[… + 1]"), None),
                (
                    2,
                    "nv.ShowToast",
                    Some("nv.ShowToast"),
                    Some(Grant::Message)
                ),
                (3, "nv.Args[2]", Some("nv.Args[3]"), None),
            ]
        );
        assert!(!report.to_string().contains("PRIVATE"));

        let depth = 2_048;
        let nested = format!("{}0{}", "nv.Args[".repeat(depth), "]".repeat(depth));
        let report = Report::for_import("Script.nvjs", &nested);
        assert_eq!(report.findings.len(), depth);
        assert!(
            report.findings[..depth - 1]
                .iter()
                .all(|item| item.member == "nv.Args[…]")
        );
        assert_eq!(report.findings[depth - 1].member, "nv.Args[0]");
    }

    #[test]
    fn the_file_name_names_the_trigger() {
        for event in ScriptEvent::ALL {
            let report = Report::new(format!("Scripts/{}.nvjs", event.stem()), "");
            assert_eq!(report.trigger, Trigger::Event(event));
            assert!(report.guide().contains(&format!("{}.luau", event.stem())));
        }
        let startup = Report::new("Startup.nvjs", "");
        assert_eq!(startup.trigger, Trigger::Command("Startup".to_owned()));
        assert!(startup.guide().contains("not the OnStartup event"));
        let plain = Report::new("Scripts/onpagechanged.nvjs", "");
        assert_eq!(plain.trigger, Trigger::Command("onpagechanged".to_owned()));
        assert!(plain.guide().contains("Script_<name>"));
        let odd = Report::new("Scripts/é", "");
        assert_eq!(odd.trigger, Trigger::Command("é".to_owned()));
        assert!(odd.portable());
        assert!(odd.grants().is_empty());
    }

    #[test]
    fn the_text_form_lists_each_line_and_what_a_port_needs() {
        let report = Report::new(
            "Scripts/OnPageChanged.nvjs",
            "var page = nv.Book.ViewPages[0]\nif (System.IO.File.Exists(page.Path)) {}\n\
             nv.Config.Background.BackgroundType = 'Check'\n",
        );
        assert_eq!(
            report.to_string(),
            "Scripts/OnPageChanged.nvjs: run by the OnPageChanged event\n\
             \x20 line 1: nv.Book.ViewPages[0] -> nv.Book.ViewPages[1] (Luau lists start at 1)\n\
             \x20 line 2: System.IO.File.Exists -> no replacement (needs the scoped file-exists check, \
             which this runtime does not offer yet)\n\
             \x20 line 3: nv.Config.Background.BackgroundType -> nv.Config.Background.BackgroundType [config]\n\
             \x20 grants for a port: config\n\
             \x20 needs a decision before a port behaves the same\n\
             \x20 OnPageChanged runs after the pages on screen change; read them from \
             nv.Book.ViewPages, starting at 1. Port it to OnPageChanged.luau. Commands it queues \
             run after it ends, and a page change they cause does not run it again.\n"
        );
        let command = Report::new("Hello.nvjs", "nv.ShowMessage('hi')");
        assert_eq!(
            command.to_string(),
            "Hello.nvjs: run by the Script_Hello command\n\
             \x20 line 1: nv.ShowMessage -> nv.ShowMessage [message]\n\
             \x20 grants for a port: message\n\
             \x20 This script runs as its Script_<name> command from a binding. Port it to \
             <name>.luau beside the original.\n"
        );
    }

    #[test]
    fn windows_and_bare_carriage_returns_end_lines_where_javascript_does() {
        let lines = |source: &str| -> Vec<(usize, String)> {
            Report::new("Scripts/Lines.nvjs", source)
                .findings
                .into_iter()
                .map(|finding| (finding.line, finding.member))
                .collect()
        };
        let continued =
            "var s = \"a\\\r\nb\"; nv.MoveFile(x, y); nv.Command.NextPage.Execute()\r\n";
        assert_eq!(
            lines(continued),
            [
                (2, "nv.MoveFile".to_owned()),
                (2, "nv.Command.NextPage.Execute".to_owned()),
            ]
        );
        let bare = "// nv.Hidden\rnv.Book.Path\r'open\rnv.Book.IsNew; return /x\r/ nv.Args\r\n/* \r */ nv.Pagemark";
        assert_eq!(
            lines(bare),
            [
                (2, "nv.Book.Path".to_owned()),
                (4, "nv.Book.IsNew".to_owned()),
                (5, "nv.Args".to_owned()),
                (7, "nv.Pagemark".to_owned()),
            ]
        );
    }

    #[test]
    fn a_part_of_a_chain_its_finding_did_not_take_is_scanned() {
        let report = Report::new(
            "Scripts/Trailing.nvjs",
            "nv.Book.Path[nv.Args[0]]; nv.Config.ImageCustomSize.Size[nv.MoveFile(a, b)]",
        );
        let rows: Vec<_> = report
            .findings
            .iter()
            .map(|finding| (finding.member.as_str(), finding.replacement.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("nv.Book.Path", Some("nv.Book.Path")),
                ("nv.Args[0]", Some("nv.Args[1]")),
                (
                    "nv.Config.ImageCustomSize.Size",
                    Some("nv.Config.ImageCustomSize.Size")
                ),
                ("nv.MoveFile", None),
            ]
        );
    }

    #[test]
    fn a_nested_chain_is_one_use() {
        let depth = 2_000;
        let source = format!("{}0{}", "nv.Args[".repeat(depth), "]".repeat(depth));
        let report = Report::new("Scripts/Nested.nvjs", &source);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].member, source);
    }

    #[test]
    fn import_spelling_keeps_static_members_and_omits_expression_text() {
        let report = Report::for_import(
            r"Scripts/Leading\OnStartup.nvjs",
            "nv /* private */ ['ShowToast']('private');\n\
             nv.Command['page.next'].Execute();\n\
             nv.Command['NextPage:2'].Execute();\n\
             nv.Command[lookup('private')].Execute();\n\
             nv['private key value'];\n\
             nv.Args[4]; nv.Args[highlight('private')];",
        );
        assert_eq!(
            report.trigger,
            Trigger::Command(r"Leading\OnStartup".to_owned())
        );
        let rows: Vec<_> = report.findings.iter().map(row).collect();
        assert_eq!(
            rows,
            [
                (
                    1,
                    "nv.ShowToast",
                    Some("nv.ShowToast"),
                    Some(Grant::Message)
                ),
                (
                    2,
                    "nv.Command[\"page.next\"].Execute",
                    Some("nv.Command[\"page.next\"]:Execute()"),
                    Some(Grant::Command)
                ),
                (3, "nv.Command[\"NextPage:2\"].Execute", None, None),
                (
                    4,
                    "nv.Command[…].Execute",
                    Some("nv.Command[…]:Execute()"),
                    Some(Grant::Command)
                ),
                (5, "nv[\"…\"]", None, None),
                (6, "nv.Args[4]", Some("nv.Args[5]"), None),
                (6, "nv.Args[…]", Some("nv.Args[… + 1]"), None),
            ]
        );
        assert!(!report.to_string().contains("private"));
        assert!(
            report.findings[2]
                .note
                .as_deref()
                .unwrap()
                .contains("clone")
        );
    }

    #[test]
    fn unclosed_brackets_are_matched_in_one_pass() {
        // Scanning ahead from every `[` for its `]` takes quadratic time here.
        let source = "nv[".repeat(50_000);
        let started = std::time::Instant::now();
        let report = Report::new("Scripts/Open.nvjs", &source);
        assert_eq!(report.findings.len(), 50_000);
        let elapsed = started.elapsed();
        assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
    }
}
