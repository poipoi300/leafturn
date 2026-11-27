//! Writes resource items as Fluent messages.
//!
//! Text stays readable: a multi-line text becomes an indented block, and only
//! what Fluent would misread is written as a string literal placeable — a
//! brace, a line that starts with a space, `[`, `*` or `.`, a trailing space,
//! an empty line or a carriage return.

use std::collections::HashSet;
use std::fmt::Write as _;

use lt_i18n::{MENU_TEXT, arg_name, message_id};

use super::ConvertError;
use super::restext::Item;
use super::upstream::reference_name;

/// Indentation of block lines and of a selection.
const INDENT: &str = "    ";

/// What a text is made of.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Piece<'s> {
    Text(&'s str),
    /// `{N}`.
    Arg(usize),
    /// `@Key` (or `@#Key`, `plain`) naming a message the bundle has.
    Reference {
        id: String,
        plain: bool,
    },
}

/// Splits upstream text into placeholders, references to `known` keys and
/// literal text. An unknown `@Name` stays literal, as upstream leaves it.
fn pieces<'s>(
    text: &'s str,
    known: &HashSet<String>,
    key: &str,
) -> Result<Vec<Piece<'s>>, ConvertError> {
    let mut pieces = Vec::new();
    let mut literal = 0;
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        let found = if rest.starts_with('{') {
            format_item(rest, key)?.map(|(length, number)| (length, Piece::Arg(number)))
        } else if let Some(after_at) = rest.strip_prefix('@') {
            reference_name(after_at).and_then(|name| {
                let (target, plain) = name
                    .strip_prefix('#')
                    .map_or((name, false), |target| (target, true));
                known.contains(target).then(|| {
                    let id = message_id(target).expect("known keys have identifiers");
                    (name.len() + 1, Piece::Reference { id, plain })
                })
            })
        } else {
            None
        };
        match found {
            Some((length, piece)) => {
                if literal < index {
                    pieces.push(Piece::Text(&text[literal..index]));
                }
                pieces.push(piece);
                index += length;
                literal = index;
            }
            None => index += rest.chars().next().map_or(1, char::len_utf8),
        }
    }
    if literal < text.len() {
        pieces.push(Piece::Text(&text[literal..]));
    }
    Ok(pieces)
}

/// A `string.Format` item at the start of `rest`: its length and argument
/// number. `None` for a brace that starts no item, such as `{File}`.
fn format_item(rest: &str, key: &str) -> Result<Option<(usize, usize)>, ConvertError> {
    let digits = rest[1..]
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len() - 1);
    if digits == 0 {
        return Ok(None);
    }
    match rest[1 + digits..].chars().next() {
        Some('}') => Ok(rest[1..=digits]
            .parse()
            .ok()
            .map(|number| (digits + 2, number))),
        Some(':' | ',') => Err(ConvertError::Unsupported {
            key: key.to_owned(),
            what: format!(
                "format item `{}`",
                rest.split_inclusive('}').next().unwrap_or(rest)
            ),
        }),
        _ => Ok(None),
    }
}

/// One line under construction: Fluent source, and whether the text that
/// ends it is still a literal character that may need escaping.
#[derive(Default)]
struct Line {
    source: String,
    /// Byte offset where a trailing literal character starts, if the line
    /// ends with literal text.
    last_literal: Option<usize>,
}

impl Line {
    fn push_literal(&mut self, c: char) {
        let escaped = match c {
            '{' => Some(r#"{"{"}"#),
            '}' => Some(r#"{"}"}"#),
            '\r' => Some(r#"{"\u000D"}"#),
            _ => None,
        };
        let start = self.source.len();
        if let Some(escaped) = escaped {
            self.source.push_str(escaped);
            self.last_literal = None;
        } else if self.source.is_empty() && matches!(c, ' ' | '[' | '*' | '.') {
            write!(self.source, "{{\"{c}\"}}").expect("writing to a String cannot fail");
            self.last_literal = None;
        } else {
            self.source.push(c);
            self.last_literal = Some(start);
        }
    }

    fn push_placeable(&mut self, source: &str) {
        self.source.push_str(source);
        self.last_literal = None;
    }

    fn finish(mut self) -> String {
        if self.source.is_empty() {
            return r#"{""}"#.to_owned();
        }
        if let Some(start) = self.last_literal
            && self.source[start..] == *" "
        {
            self.source.truncate(start);
            self.source.push_str(r#"{" "}"#);
        }
        self.source
    }
}

/// The Fluent source lines of a text. Without `multiline`, a line break is
/// written as a `\u000A` literal and the result is one line.
fn lines(pieces: &[Piece<'_>], multiline: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = Line::default();
    for piece in pieces {
        match piece {
            Piece::Text(text) => {
                for c in text.chars() {
                    if c != '\n' {
                        line.push_literal(c);
                    } else if multiline {
                        lines.push(std::mem::take(&mut line).finish());
                    } else {
                        line.push_placeable(r#"{"\u000A"}"#);
                    }
                }
            }
            Piece::Arg(number) => line.push_placeable(&format!("{{ ${} }}", arg_name(*number))),
            Piece::Reference { id, plain: false } => line.push_placeable(&format!("{{ {id} }}")),
            Piece::Reference { id, plain: true } => {
                line.push_placeable(&format!("{{ {MENU_TEXT}({id}) }}"));
            }
        }
    }
    lines.push(line.finish());
    lines
}

/// The Fluent message for a resource item, ending in a newline.
///
/// A text becomes the message value, on the same line when it has one line
/// and as an indented block otherwise. Case variants become a selection on
/// `$arg0` with one numeric variant per pattern and the text as the default.
///
/// # Errors
///
/// Fails for a key that has no Fluent identifier, a pattern that is not a
/// plain number or repeats one, and a `string.Format` item with a format or
/// alignment.
pub fn message(key: &str, item: &Item, known: &HashSet<String>) -> Result<String, ConvertError> {
    let id = message_id(key).ok_or_else(|| ConvertError::InvalidKey(key.to_owned()))?;
    if item.cases.is_empty() {
        let lines = lines(&pieces(&item.text, known, key)?, true);
        return Ok(match lines.as_slice() {
            [line] => format!("{id} = {line}\n"),
            _ => {
                let mut message = format!("{id} =\n");
                for line in &lines {
                    writeln!(message, "{INDENT}{line}").expect("writing to a String cannot fail");
                }
                message
            }
        });
    }
    let mut message = format!("{id} =\n{INDENT}{{ ${} ->\n", arg_name(0));
    let mut seen = HashSet::new();
    for (pattern, text) in &item.cases {
        let canonical = pattern
            .parse::<u32>()
            .is_ok_and(|number| number.to_string() == *pattern);
        if !canonical || !seen.insert(pattern) {
            return Err(ConvertError::Unsupported {
                key: key.to_owned(),
                what: format!("case pattern `{pattern}`"),
            });
        }
        let value = lines(&pieces(text, known, key)?, false).remove(0);
        writeln!(message, "{INDENT}{INDENT}[{pattern}] {value}")
            .expect("writing to a String cannot fail");
    }
    let default = lines(&pieces(&item.text, known, key)?, false).remove(0);
    writeln!(message, "{INDENT}   *[other] {default}\n{INDENT}}}")
        .expect("writing to a String cannot fail");
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(text: &str) -> Item {
        Item {
            text: text.to_owned(),
            cases: Vec::new(),
        }
    }

    fn known(keys: &[&str]) -> HashSet<String> {
        keys.iter().map(|key| (*key).to_owned()).collect()
    }

    fn render(key: &str, text: &str) -> String {
        message(key, &item(text), &known(&["Word.None", "Menu.Open"])).unwrap()
    }

    #[test]
    fn single_lines_keep_their_text() {
        assert_eq!(
            render("Book.Title", "Plain text"),
            "Book-Title = Plain text\n"
        );
        assert_eq!(
            render("A", "{0} of {1} pages"),
            "A = { $arg0 } of { $arg1 } pages\n"
        );
        assert_eq!(
            render("A", "Use {File}, not {x} or {} or {12"),
            r#"A = Use {"{"}File{"}"}, not {"{"}x{"}"} or {"{"}{"}"} or {"{"}12"#.to_owned() + "\n"
        );
        assert_eq!(
            render(
                "A",
                "@Word.None and @#Menu.Open, but @Unknown.Key, mail@x and @"
            ),
            "A = { Word-None } and { MENU_TEXT(Menu-Open) }, but @Unknown.Key, mail@x and @\n"
        );
        assert_eq!(
            render("A", "[x] *y .z trailing "),
            r#"A = {"["}x] *y .z trailing{" "}"#.to_owned() + "\n"
        );
        assert_eq!(render("A", "a\rb"), "A = a{\"\\u000D\"}b\n");
        assert_eq!(render("_Manual.S1", "x"), "nv_Manual-S1 = x\n");
    }

    #[test]
    fn line_breaks_make_indented_blocks() {
        assert_eq!(
            render("A", "first\n second\n\n.third\n*[x]\n"),
            "A =\n    first\n    {\" \"}second\n    {\"\"}\n    {\".\"}third\n    {\"*\"}[x]\n    {\"\"}\n"
        );
        assert_eq!(render("A", "\nlead"), "A =\n    {\"\"}\n    lead\n");
    }

    #[test]
    fn cases_become_a_selection_on_the_first_argument() {
        let paged = Item {
            text: "{0} pages\nmore".to_owned(),
            cases: vec![("1".to_owned(), "{0} page".to_owned())],
        };
        assert_eq!(
            message("Book.Page", &paged, &known(&[])).unwrap(),
            "Book-Page =\n    { $arg0 ->\n        [1] { $arg0 } page\n       *[other] { $arg0 } pages{\"\\u000A\"}more\n    }\n"
        );
        let only_case = Item {
            text: String::new(),
            cases: vec![("0".to_owned(), "none".to_owned())],
        };
        assert!(
            message("A", &only_case, &known(&[]))
                .unwrap()
                .contains("*[other] {\"\"}")
        );
        for pattern in ["01", "x", "1|2", "-1"] {
            let unsupported = Item {
                text: "t".to_owned(),
                cases: vec![(pattern.to_owned(), "u".to_owned())],
            };
            let error = message("A", &unsupported, &known(&[])).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("`A`: unsupported case pattern `{pattern}`")
            );
        }
        let repeated = Item {
            text: "t".to_owned(),
            cases: vec![
                ("1".to_owned(), "u".to_owned()),
                ("1".to_owned(), "v".to_owned()),
            ],
        };
        assert!(message("A", &repeated, &known(&[])).is_err());
    }

    #[test]
    fn unconvertible_input_is_refused() {
        assert_eq!(
            message("A B", &item("x"), &known(&[]))
                .unwrap_err()
                .to_string(),
            "`A B` has no Fluent identifier"
        );
        for text in ["{0:N0} items", "{1,5}"] {
            let error = message("A", &item(text), &known(&[])).unwrap_err();
            assert!(
                error.to_string().contains("unsupported format item"),
                "{error}"
            );
        }
    }
}
