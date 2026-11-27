//! Hardened XML parsing over `roxmltree`.
//!
//! Blocks XXE and billion-laughs / entity-expansion attacks by refusing entity
//! declarations and non-empty DTD subsets while still accepting standard EPUB
//! `<!DOCTYPE html>` and `<!DOCTYPE ncx PUBLIC ...>` declarations, and enforces
//! strict byte and node caps.

use lt_format_api::{Limit, ProviderError};
use roxmltree::{Document, ParsingOptions};

/// Maximum DOM nodes admitted in a single parsed XML/XHTML document.
pub const MAX_XML_NODES: u32 = 100_000;

/// Parses UTF-8 XML bytes with strict entity/DTD and node-count caps.
///
/// # Errors
///
/// Returns [`ProviderError::LimitExceeded`] when `bytes.len() > max_bytes` or
/// the node cap is exceeded, and [`ProviderError::Corrupt`] on invalid UTF-8,
/// entity declarations, internal DTD subsets, or malformed XML.
pub fn parse_xml<'a>(bytes: &'a [u8], max_bytes: usize) -> Result<Document<'a>, ProviderError> {
    if bytes.len() > max_bytes {
        return Err(ProviderError::LimitExceeded(Limit::Memory));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ProviderError::Corrupt("XML document is not valid UTF-8".into()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);

    if contains_ascii_case_insensitive(text.as_bytes(), b"<!entity") {
        return Err(ProviderError::Corrupt(
            "XML entity declarations are forbidden".into(),
        ));
    }
    reject_internal_dtd_subset(text.as_bytes())?;

    let options = ParsingOptions {
        // External PUBLIC/SYSTEM DOCTYPE headers (standard in EPUB 2 NCX and
        // XHTML 1.1) are accepted while internal DTD subsets and entity
        // declarations are rejected above and `entity_resolver` stays `None`.
        allow_dtd: true,
        nodes_limit: MAX_XML_NODES,
        entity_resolver: None,
    };
    Document::parse_with_options(text, options).map_err(|err| match err {
        roxmltree::Error::NodesLimitReached => ProviderError::LimitExceeded(Limit::Memory),
        other => ProviderError::Corrupt(format!("malformed XML: {other}")),
    })
}

fn reject_internal_dtd_subset(bytes: &[u8]) -> Result<(), ProviderError> {
    const DOCTYPE: &[u8] = b"<!doctype";
    let mut i = 0;
    while i + DOCTYPE.len() <= bytes.len() {
        if bytes[i..i + DOCTYPE.len()].eq_ignore_ascii_case(DOCTYPE) {
            let mut j = i + DOCTYPE.len();
            let mut quote: Option<u8> = None;
            while j < bytes.len() {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'[' {
                    return Err(ProviderError::Corrupt(
                        "XML internal DTD subsets are forbidden".into(),
                    ));
                } else if b == b'>' {
                    break;
                }
                j += 1;
            }
            i = j;
        }
        i += 1;
    }
    Ok(())
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}
