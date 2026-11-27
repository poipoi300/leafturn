//! Safe archive path normalization, percent-decoding, and relative resolution.

use lt_format_api::ProviderError;

/// Percent-decodes an RFC 3986 URI path segment string into UTF-8.
///
/// # Errors
///
/// Returns [`ProviderError::Corrupt`] on malformed `%XX` escapes or invalid UTF-8.
pub fn percent_decode(input: &str) -> Result<String, ProviderError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2)) else {
                return Err(ProviderError::Corrupt(format!(
                    "truncated percent-escape in path: {input}"
                )));
            };
            let (Some(hi), Some(lo)) = (hex_nibble(hi), hex_nibble(lo)) else {
                return Err(ProviderError::Corrupt(format!(
                    "invalid percent-escape in path: {input}"
                )));
            };
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| ProviderError::Corrupt(format!("non-UTF-8 percent-decoded path: {input}")))
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Normalizes a raw ZIP entry path relative to the archive root.
///
/// Converts Windows backslashes to `/`, drops leading `./` segments, and
/// rejects NUL bytes, leading `/` or `..` traversal segments.
pub fn normalize_zip_path(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for part in replaced.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            segment => parts.push(segment),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Returns true when `href` starts with a URI scheme such as `http:` or `data:`.
#[must_use]
pub fn has_uri_scheme(href: &str) -> bool {
    let Some((scheme, _)) = href.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Resolves a rootfile or container-relative path against the archive root.
///
/// # Errors
///
/// Returns [`ProviderError::Corrupt`] if the path is empty, has a URI scheme,
/// starts with `/`, contains NUL, or escapes the archive root via `..`.
pub fn resolve_root_path(href: &str) -> Result<String, ProviderError> {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return Err(ProviderError::Corrupt("empty archive path".into()));
    }
    if has_uri_scheme(trimmed) {
        return Err(ProviderError::Corrupt(format!(
            "external URI scheme not allowed for container path: {trimmed}"
        )));
    }
    resolve_relative("", trimmed)?
        .ok_or_else(|| ProviderError::Corrupt(format!("invalid container path: {trimmed}")))
}

/// Resolves `href` relative to `base_file` (an archive-relative file path, or
/// `""` for the archive root).
///
/// Strips `#fragment` and `?query` components and percent-decodes the path.
/// Returns `Ok(None)` for external URI schemes (such as `https://` or `data:`),
/// which image-only EPUBs must ignore rather than read as local files.
///
/// # Errors
///
/// Returns [`ProviderError::Corrupt`] if `href` attempts path traversal outside
/// the archive root (`..` above root or leading `/`), contains NUL, or has a
/// malformed percent escape.
pub fn resolve_relative(base_file: &str, href: &str) -> Result<Option<String>, ProviderError> {
    let trimmed = href.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if has_uri_scheme(trimmed) {
        return Ok(None);
    }
    // Strip fragment and query before decoding.
    let without_fragment = trimmed.split('#').next().unwrap_or("");
    let path_part = without_fragment.split('?').next().unwrap_or("");
    if path_part.is_empty() {
        // Pure fragment reference (e.g. `#section1`) targets `base_file` itself.
        return Ok((!base_file.is_empty()).then(|| base_file.to_owned()));
    }

    let decoded = percent_decode(path_part)?;
    if decoded.contains('\0') {
        return Err(ProviderError::Corrupt(
            "NUL byte in archive reference path".into(),
        ));
    }
    if decoded.starts_with('/') || decoded.starts_with('\\') {
        return Err(ProviderError::Corrupt(format!(
            "absolute path escapes archive root: {href}"
        )));
    }
    let normalized = decoded.replace('\\', "/");

    let mut stack: Vec<&str> = Vec::new();
    if let Some((dir, _)) = base_file.rsplit_once('/') {
        for segment in dir.split('/') {
            if !segment.is_empty() {
                stack.push(segment);
            }
        }
    }

    for segment in normalized.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err(ProviderError::Corrupt(format!(
                        "path traversal outside archive root: {href}"
                    )));
                }
            }
            part => stack.push(part),
        }
    }

    if stack.is_empty() {
        return Err(ProviderError::Corrupt(format!(
            "reference resolves to archive root: {href}"
        )));
    }
    Ok(Some(stack.join("/")))
}
