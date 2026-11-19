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
    /// Neither reader accepts the text.
    #[error("not JSON ({strict}) nor JSON with comments or trailing commas ({relaxed})")]
    Syntax {
        /// Why the plain reader refused.
        strict: serde_json::Error,
        /// Why the relaxed reader refused.
        relaxed: json5::Error,
    },
}

/// Parses a save file, accepting a UTF-8 byte-order mark.
pub fn parse(bytes: &[u8]) -> Result<(Value, Dialect), JsonError> {
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes))?;
    let strict = match serde_json::from_str(text) {
        Ok(value) => return Ok((value, Dialect::Strict)),
        Err(error) => error,
    };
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
}
