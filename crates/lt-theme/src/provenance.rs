//! Where each resolved token came from, for the live token inspector: the
//! expression that set it and the line of the theme file that holds it.

use std::collections::{BTreeMap, HashMap};

use crate::ColorToken;

/// One step of a path into a JSON document.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Segment {
    /// An object property.
    Key(String),
    /// An array element.
    Index(usize),
}

impl Segment {
    /// A property segment.
    pub fn key(key: impl Into<String>) -> Self {
        Self::Key(key.into())
    }
}

/// The 1-based line of every object property in JSON or JSON5 text, by path.
///
/// The text has already parsed, so the scan only follows its structure:
/// strings, comments, brackets, colons and commas. A property's line is the
/// line its name starts on.
#[must_use]
pub fn key_lines(text: &str) -> HashMap<Vec<Segment>, usize> {
    let tokens = lex(text);
    let mut lines = HashMap::new();
    let mut path: Vec<Segment> = Vec::new();
    // Each open container and whether it added a segment to `path`.
    let mut stack: Vec<(Frame, bool)> = Vec::new();
    for (position, (token, line)) in tokens.iter().enumerate() {
        match token {
            Token::Open(bracket) => {
                let pushed = value_segment(stack.last(), &mut path);
                let frame = if *bracket == '{' {
                    Frame::Object {
                        key: None,
                        awaiting_key: true,
                    }
                } else {
                    Frame::Array { index: 0 }
                };
                stack.push((frame, pushed));
            }
            Token::Close => {
                if let Some((_, true)) = stack.pop() {
                    path.pop();
                }
            }
            Token::Text(text) => {
                let is_key = matches!(tokens.get(position + 1), Some((Token::Colon, _)));
                if let Some((
                    Frame::Object {
                        key,
                        awaiting_key: awaiting @ true,
                    },
                    _,
                )) = stack.last_mut()
                    && is_key
                {
                    let mut at = path.clone();
                    at.push(Segment::Key(text.clone()));
                    // A repeated key is parsed last-wins, so it points there.
                    lines.insert(at, *line);
                    *key = Some(text.clone());
                    *awaiting = false;
                }
            }
            Token::Colon => {}
            Token::Comma => match stack.last_mut() {
                Some((Frame::Object { awaiting_key, .. }, _)) => *awaiting_key = true,
                Some((Frame::Array { index }, _)) => *index += 1,
                None => {}
            },
        }
    }
    lines
}

#[derive(Debug)]
enum Frame {
    Object {
        key: Option<String>,
        awaiting_key: bool,
    },
    Array {
        index: usize,
    },
}

/// Adds the segment a container value starts under, if it has a parent.
fn value_segment(parent: Option<&(Frame, bool)>, path: &mut Vec<Segment>) -> bool {
    match parent {
        Some((Frame::Object { key: Some(key), .. }, _)) => {
            path.push(Segment::Key(key.clone()));
            true
        }
        Some((Frame::Array { index }, _)) => {
            path.push(Segment::Index(*index));
            true
        }
        Some((Frame::Object { key: None, .. }, _)) | None => false,
    }
}

#[derive(Debug, PartialEq)]
enum Token {
    Open(char),
    Close,
    Colon,
    Comma,
    /// A string's contents or a bare word.
    Text(String),
}

fn lex(text: &str) -> Vec<(Token, usize)> {
    let mut tokens = Vec::new();
    let mut line = 1;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => line += 1,
            '{' | '[' => tokens.push((Token::Open(c), line)),
            '}' | ']' => tokens.push((Token::Close, line)),
            ':' => tokens.push((Token::Colon, line)),
            ',' => tokens.push((Token::Comma, line)),
            '/' if chars.peek() == Some(&'/') => {
                for inside in chars.by_ref() {
                    if inside == '\n' {
                        line += 1;
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut previous = ' ';
                for inside in chars.by_ref() {
                    if inside == '\n' {
                        line += 1;
                    }
                    if previous == '*' && inside == '/' {
                        break;
                    }
                    previous = inside;
                }
            }
            '"' | '\'' => {
                let start = line;
                let mut value = String::new();
                while let Some(inside) = chars.next() {
                    match inside {
                        '\\' => {
                            if let Some(escaped) = chars.next() {
                                if escaped == '\n' {
                                    line += 1;
                                }
                                value.push(escaped);
                            }
                        }
                        end if end == c => break,
                        other => {
                            if other == '\n' {
                                line += 1;
                            }
                            value.push(other);
                        }
                    }
                }
                tokens.push((Token::Text(value), start));
            }
            c if c.is_whitespace() => {}
            c => {
                let mut word = String::from(c);
                while let Some(&next) = chars.peek() {
                    if next.is_whitespace() || "{}[]:,\"'/".contains(next) {
                        break;
                    }
                    word.push(next);
                    chars.next();
                }
                tokens.push((Token::Text(word), line));
            }
        }
    }
    tokens
}

/// What set a token's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OriginKind {
    /// The token's own property in the variant's `leafturn` object.
    Token,
    /// The Kit colour the token defaults to, such as `colors.background`.
    Kit(&'static str),
    /// A primitive in the variant's `palette` object.
    Palette,
    /// Leafturn's default for the token.
    Default,
}

/// Where one resolved value came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    /// The expression as written, or the default expression.
    pub expression: String,
    /// What set it.
    pub kind: OriginKind,
    /// The 1-based line that sets it, when a file does.
    pub line: Option<usize>,
    /// The file that sets it, when it is not the theme file itself, such as
    /// the built-in NeeView theme an imported theme is based on.
    pub file: Option<String>,
}

impl Origin {
    /// The reference the expression starts with, without its `$` and alpha.
    #[must_use]
    pub fn reference(&self) -> Option<&str> {
        let reference = self.expression.trim().strip_prefix('$')?;
        Some(
            reference
                .split_once('/')
                .map_or(reference, |(target, _)| target)
                .trim(),
        )
    }
}

/// The origins of one variant's tokens and palette entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Provenance {
    pub(crate) tokens: BTreeMap<&'static str, Origin>,
    pub(crate) palette: BTreeMap<String, Origin>,
}

impl Provenance {
    /// Where the token with dotted key `key` came from.
    #[must_use]
    pub fn token(&self, key: &str) -> Option<&Origin> {
        self.tokens.get(key)
    }

    /// Where a colour token came from.
    #[must_use]
    pub fn color(&self, token: ColorToken) -> &Origin {
        &self.tokens[token.key()]
    }

    /// Where the palette entry `name` came from.
    #[must_use]
    pub fn palette(&self, name: &str) -> Option<&Origin> {
        self.palette.get(name)
    }

    /// The palette entries, by name.
    pub fn palette_entries(&self) -> impl Iterator<Item = (&str, &Origin)> {
        self.palette
            .iter()
            .map(|(name, origin)| (name.as_str(), origin))
    }

    /// The references a token's value follows, from the token itself to the
    /// expression that ends in a literal. Palette entries are named
    /// `palette.<name>`.
    #[must_use]
    pub fn chain(&self, key: &str) -> Vec<(String, &Origin)> {
        let mut chain = Vec::new();
        let mut next = Some(key.to_owned());
        while let Some(name) = next.take() {
            let origin = match name.strip_prefix("palette.") {
                Some(entry) => self.palette(entry),
                None => self.token(&name),
            };
            let Some(origin) = origin else {
                break;
            };
            if chain.iter().any(|(seen, _)| *seen == name) {
                break;
            }
            next = origin.reference().map(str::to_owned);
            chain.push((name, origin));
        }
        chain
    }

    /// Records where an imported palette came from instead of the generated
    /// document's lines.
    pub(crate) fn relocate_palette(
        &mut self,
        mut locate: impl FnMut(&str) -> (Option<usize>, Option<String>),
    ) {
        for (name, origin) in &mut self.palette {
            (origin.line, origin.file) = locate(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &[Segment], lines: &HashMap<Vec<Segment>, usize>) -> Option<usize> {
        lines.get(path).copied()
    }

    #[test]
    fn key_lines_follow_json5_structure() {
        let text = r##"{
  // a comment with "quotes" and {braces}
  name: 'Paper',  /* block
  comment */ themes: [
    {leafturn: {'osd.background': "#fff",
      "list.focus.border": '$osd.foreground / 0.5'},},
    {"colors": {"background": "a\"b\
c", foreground: "x"}}
  ],
  "tail": [1, [2, {"deep": true}]]
}"##;
        let lines = key_lines(text);
        let key = Segment::key;
        assert_eq!(at(&[key("name")], &lines), Some(3));
        assert_eq!(at(&[key("themes")], &lines), Some(4));
        assert_eq!(
            at(&[key("themes"), Segment::Index(0), key("leafturn")], &lines),
            Some(5)
        );
        assert_eq!(
            at(
                &[
                    key("themes"),
                    Segment::Index(0),
                    key("leafturn"),
                    key("osd.background")
                ],
                &lines
            ),
            Some(5)
        );
        assert_eq!(
            at(
                &[
                    key("themes"),
                    Segment::Index(0),
                    key("leafturn"),
                    key("list.focus.border")
                ],
                &lines
            ),
            Some(6)
        );
        assert_eq!(
            at(
                &[
                    key("themes"),
                    Segment::Index(1),
                    key("colors"),
                    key("foreground")
                ],
                &lines
            ),
            Some(8)
        );
        assert_eq!(at(&[key("tail")], &lines), Some(10));
        assert_eq!(
            at(
                &[
                    key("tail"),
                    Segment::Index(1),
                    Segment::Index(1),
                    key("deep")
                ],
                &lines
            ),
            Some(10)
        );
        // Values are never mistaken for keys, and nothing breaks on a stray
        // closer or a lone value.
        assert!(lines.keys().all(|path| path.last() != Some(&key("Paper"))));
        assert!(key_lines("]} 3, x").is_empty());
        assert!(key_lines("").is_empty());
        assert_eq!(key_lines("{a:1,'b':2}").len(), 2);
    }

    #[test]
    fn a_repeated_key_points_at_the_value_that_wins() {
        // JSON5 keeps the last of a repeated key, so its line is the one shown.
        let lines = key_lines("{\n  name: 'first',\n  name: 'second'\n}");
        assert_eq!(at(&[Segment::key("name")], &lines), Some(3));
    }

    #[test]
    fn chains_follow_references_to_their_literal_and_stop_at_loops() {
        let origin = |expression: &str, kind| Origin {
            expression: expression.into(),
            kind,
            line: None,
            file: None,
        };
        let mut provenance = Provenance::default();
        provenance.tokens.insert(
            "list.focus.border",
            origin("$osd.foreground / 0.5", OriginKind::Token),
        );
        provenance
            .tokens
            .insert("osd.foreground", origin("$palette.Ink", OriginKind::Token));
        provenance
            .palette
            .insert("Ink".into(), origin("#123456", OriginKind::Palette));
        provenance
            .palette
            .insert("Loop".into(), origin("$palette.Loop", OriginKind::Palette));
        let names: Vec<_> = provenance
            .chain("list.focus.border")
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(
            names,
            ["list.focus.border", "osd.foreground", "palette.Ink"]
        );
        assert_eq!(provenance.chain("palette.Loop").len(), 1);
        assert!(provenance.chain("missing").is_empty());
        assert_eq!(provenance.palette_entries().count(), 2);
        assert_eq!(
            origin("  $osd.foreground", OriginKind::Default).reference(),
            Some("osd.foreground")
        );
        assert_eq!(origin("#fff", OriginKind::Default).reference(), None);
        provenance.relocate_palette(|name| (Some(name.len()), Some("base".into())));
        assert_eq!(provenance.palette("Ink").unwrap().line, Some(3));
        assert_eq!(
            provenance.palette("Loop").unwrap().file.as_deref(),
            Some("base")
        );
    }
}
