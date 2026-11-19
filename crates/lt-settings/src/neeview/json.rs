//! Reads save files the way NeeView's `System.Text.Json` options do:
//! comments are skipped and trailing commas allowed
//! (`UserSettingTools.CreateCommonSerializerOptions`).

use serde_json::Value;

/// How a document had to be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// Plain JSON, as NeeView writes it.
    Strict,
    /// Needed the relaxed reader, so the file was edited by hand.
    Relaxed,
}

/// A save file that is not readable as JSON.
#[derive(Debug, thiserror::Error)]
pub enum JsonError {
    /// The bytes are not UTF-8 text.
    #[error("not UTF-8 text: {0}")]
    Encoding(#[from] std::str::Utf8Error),
    /// Arrays and objects are nested deeper than any save file NeeView writes.
    #[error("nested more than {MAX_DEPTH} levels deep")]
    TooDeep,
    /// Neither reader accepts the text.
    #[error("not JSON ({strict}) nor JSON with comments or trailing commas ({relaxed})")]
    Syntax {
        /// Why the plain reader refused.
        strict: serde_json::Error,
        /// Why the relaxed reader refused.
        relaxed: json5::Error,
    },
}

/// The nesting `serde_json` accepts. The relaxed reader has no limit of its
/// own and recurses per level, so the same bound is applied before it runs;
/// the importer's own walks over the parsed tree rely on it too.
const MAX_DEPTH: usize = 128;
/// What ends a `//` comment for the relaxed reader (JSON5 line terminators).
const LINE_TERMINATORS: [char; 4] = ['\n', '\r', '\u{2028}', '\u{2029}'];

/// The deepest nesting of `[` and `{` in JSON text, ignoring brackets inside
/// strings and comments.
fn nesting_depth(text: &str) -> usize {
    let (mut depth, mut deepest) = (0usize, 0usize);
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '[' | '{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            ']' | '}' => depth = depth.saturating_sub(1),
            quote @ ('"' | '\'') => {
                while let Some(inside) = characters.next() {
                    match inside {
                        '\\' => {
                            characters.next();
                        }
                        end if end == quote => break,
                        _ => {}
                    }
                }
            }
            '/' if characters.peek() == Some(&'/') => {
                characters.by_ref().find(|ch| LINE_TERMINATORS.contains(ch));
            }
            '/' if characters.peek() == Some(&'*') => {
                characters.next();
                let mut previous = ' ';
                for inside in characters.by_ref() {
                    if previous == '*' && inside == '/' {
                        break;
                    }
                    previous = inside;
                }
            }
            _ => {}
        }
    }
    deepest
}

/// Parses a save file, accepting a UTF-8 byte-order mark.
pub fn parse(bytes: &[u8]) -> Result<(Value, Dialect), JsonError> {
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes))?;
    let strict = match serde_json::from_str(text) {
        Ok(value) => return Ok((value, Dialect::Strict)),
        Err(error) => error,
    };
    if nesting_depth(text) > MAX_DEPTH {
        return Err(JsonError::TooDeep);
    }
    match json5::from_str(text) {
        Ok(value) => Ok((value, Dialect::Relaxed)),
        Err(relaxed) => Err(JsonError::Syntax { strict, relaxed }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strict_json_keeps_key_order() {
        let (value, dialect) = parse(b"\xEF\xBB\xBF{\"b\": 1, \"a\": 2}").unwrap();
        assert_eq!(dialect, Dialect::Strict);
        let keys: Vec<_> = value.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["b", "a"]);
    }

    #[test]
    fn comments_and_trailing_commas_are_read_as_relaxed() {
        let (value, dialect) = parse(b"{ // note\n \"a\": [1, 2,], }").unwrap();
        assert_eq!(dialect, Dialect::Relaxed);
        assert_eq!(value, json!({"a": [1, 2]}));
    }

    #[test]
    fn garbage_reports_both_readers_and_bad_encoding_is_not_guessed_at() {
        let message = parse(b"{ nope").unwrap_err().to_string();
        assert!(message.starts_with("not JSON ("), "{message}");
        let latin1 = parse(b"{\"a\": \"caf\xE9\"}").unwrap_err();
        assert!(matches!(latin1, JsonError::Encoding(_)), "{latin1}");
    }

    #[test]
    fn nesting_beyond_the_strict_readers_limit_is_refused_before_the_relaxed_reader() {
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(matches!(parse(deep.as_bytes()), Err(JsonError::TooDeep)));
        let relaxed_deep = format!("// x\n{}1,{}", "[".repeat(200), "]".repeat(200));
        assert!(matches!(
            parse(relaxed_deep.as_bytes()),
            Err(JsonError::TooDeep)
        ));

        let shallow = format!("{}1,{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert_eq!(parse(shallow.as_bytes()).unwrap().1, Dialect::Relaxed);
    }

    #[test]
    fn brackets_in_strings_and_comments_do_not_count_as_nesting() {
        assert_eq!(
            nesting_depth(r#"{"a": "[[[[", 'b': '{{\'{', "c\"[": [1]}"#),
            2
        );
        assert_eq!(nesting_depth("[ // [[[\n /* {{{ * / [ */ {} ]"), 2);
        for terminator in LINE_TERMINATORS {
            let hidden = format!("// note{terminator}{}", "[".repeat(200));
            assert_eq!(
                nesting_depth(&hidden),
                200,
                "{terminator:?} ends a line comment"
            );
            assert!(matches!(parse(hidden.as_bytes()), Err(JsonError::TooDeep)));
        }
        assert_eq!(nesting_depth("]]] [ \"unterminated [["), 1);
        assert_eq!(nesting_depth("[ /* unterminated {{"), 1);
    }
}
