//! Shared scene-worker types: camera ticks, bounds, and external buffer URIs.
//!
//! These ride on `lt:format` and `lt:stream@1` as extra messages. A scene
//! worker never opens a path. External buffers are either inline `data:` URIs
//! under [`MAX_DATA_URI`] or relative names the host has already granted.

use crate::{Limit, ProviderError};

/// Decoded bytes of one inline `data:` buffer.
pub const MAX_DATA_URI: usize = 1 << 20;

/// Longest URI the worker will classify.
const MAX_URI_CHARS: usize = 1024;

/// One host tick. Integers keep the message `Eq` and exact on the wire.
///
/// Angles are millidegrees. Pan components are thousandths of the scene
/// radius. `zoom` is thousandths subtracted from a factor of one, so `200`
/// moves the camera closer by a fifth. `reset` restores the framed camera
/// before the deltas are applied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SceneTick {
    /// Milliseconds the host advanced. Informational; at most ten seconds.
    pub dt_ms: u32,
    /// Yaw delta, millidegrees.
    pub orbit_yaw: i32,
    /// Pitch delta, millidegrees.
    pub orbit_pitch: i32,
    /// Horizontal pan, thousandths of the scene radius.
    pub pan_x: i32,
    /// Vertical pan, thousandths of the scene radius.
    pub pan_y: i32,
    /// Zoom delta in thousandths. Positive moves closer.
    pub zoom: i32,
    /// Viewport width in pixels.
    pub viewport_w: u32,
    /// Viewport height in pixels.
    pub viewport_h: u32,
    /// Restore the default framing before applying the other fields.
    pub reset: bool,
}

impl SceneTick {
    /// Whether the numbers are inside the protocol bounds.
    #[must_use]
    pub const fn is_bounded(self) -> bool {
        self.dt_ms <= 10_000
            && self.viewport_w > 0
            && self.viewport_h > 0
            && self.viewport_w <= 512
            && self.viewport_h <= 512
            && self.orbit_yaw >= -180_000
            && self.orbit_yaw <= 180_000
            && self.orbit_pitch >= -180_000
            && self.orbit_pitch <= 180_000
            && self.pan_x >= -4_000
            && self.pan_x <= 4_000
            && self.pan_y >= -4_000
            && self.pan_y <= 4_000
            && self.zoom >= -900
            && self.zoom <= 900
    }
}

/// Axis-aligned bounds in millimetres of glTF metres, plus the counts the
/// worker admitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SceneBounds {
    /// Minimum X.
    pub min_x: i32,
    /// Minimum Y.
    pub min_y: i32,
    /// Minimum Z.
    pub min_z: i32,
    /// Maximum X.
    pub max_x: i32,
    /// Maximum Y.
    pub max_y: i32,
    /// Maximum Z.
    pub max_z: i32,
    /// Triangles admitted.
    pub triangles: u32,
    /// Nodes admitted.
    pub nodes: u32,
    /// Meshes admitted.
    pub meshes: u32,
}

/// Where an external buffer's bytes come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalBuffer {
    /// Decoded `data:` payload.
    Inline(Vec<u8>),
    /// Normalised relative name the host may grant.
    Relative(String),
}

/// Maximum raw `data:` URI length admitted before base64 decoding.
/// Leaves room for the media-type header, base64 expansion (`4/3`), and
/// occasional line breaks without allocating unbounded memory.
const MAX_DATA_URI_CHARS: usize = MAX_DATA_URI * 2;

/// Classifies a glTF buffer or image URI.
///
/// # Errors
///
/// [`ProviderError::Corrupt`] for a URI the worker must not resolve, and
/// [`ProviderError::LimitExceeded`] when a `data:` payload is over
/// [`MAX_DATA_URI`].
pub fn classify_buffer_uri(uri: &str) -> Result<ExternalBuffer, ProviderError> {
    if uri.is_empty() || uri.contains('\0') {
        return Err(ProviderError::Corrupt(
            "buffer URI is empty or unsafe".into(),
        ));
    }
    if let Some(rest) = split_data_scheme(uri) {
        return decode_data_uri(rest);
    }
    if uri.len() > MAX_URI_CHARS {
        return Err(ProviderError::Corrupt(
            "buffer URI is empty or unsafe".into(),
        ));
    }
    let head = uri.split(['?', '#']).next().unwrap_or(uri);
    if split_scheme(head)?.is_some() {
        return Err(ProviderError::Corrupt(
            "buffer URI is not a granted relative path".into(),
        ));
    }
    let decoded = percent_decode(head)?;
    let relative = normalize_relative(&decoded)?;
    Ok(ExternalBuffer::Relative(relative))
}

fn split_data_scheme(uri: &str) -> Option<&str> {
    let prefix = uri.get(..5)?;
    prefix.eq_ignore_ascii_case("data:").then(|| &uri[5..])
}

/// `Some(payload)` when `uri` is a `data:` URI. `None` when it has no scheme,
/// so the caller treats it as a relative path. Any other scheme is an error.
fn split_scheme(uri: &str) -> Result<Option<&str>, ProviderError> {
    let Some(colon) = uri.bytes().position(|byte| byte == b':') else {
        return Ok(None);
    };
    let scheme = &uri[..colon];
    let scheme_ok = !scheme.is_empty()
        && scheme.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'.' || byte == b'-'
        });
    if !scheme_ok {
        return Err(ProviderError::Corrupt(
            "buffer URI is not a granted relative path".into(),
        ));
    }
    let rest = &uri[colon + 1..];
    if scheme.eq_ignore_ascii_case("data") {
        Ok(Some(rest))
    } else {
        Err(ProviderError::Corrupt(
            "buffer URI is not a granted relative path".into(),
        ))
    }
}

fn decode_data_uri(rest: &str) -> Result<ExternalBuffer, ProviderError> {
    if rest.len() > MAX_DATA_URI_CHARS {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let Some((meta, payload)) = rest.split_once(',') else {
        return Err(ProviderError::Corrupt("data URI has no payload".into()));
    };
    if !meta
        .split(';')
        .any(|part| part.eq_ignore_ascii_case("base64"))
    {
        return Err(ProviderError::Corrupt("data URI is not base64".into()));
    }
    let decoded = decode_base64(payload)?;
    if decoded.len() > MAX_DATA_URI {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    Ok(ExternalBuffer::Inline(decoded))
}

fn normalize_relative(decoded: &str) -> Result<String, ProviderError> {
    if decoded.is_empty()
        || decoded.starts_with('/')
        || decoded.starts_with('\\')
        || decoded.contains('\\')
        || decoded.contains(':')
        || decoded.contains('\0')
    {
        return Err(ProviderError::Corrupt(
            "buffer URI is not a granted relative path".into(),
        ));
    }
    let mut parts = Vec::new();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(ProviderError::Corrupt(
                    "buffer URI is not a granted relative path".into(),
                ));
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return Err(ProviderError::Corrupt(
            "buffer URI is not a granted relative path".into(),
        ));
    }
    Ok(parts.join("/"))
}

fn percent_decode(input: &str) -> Result<String, ProviderError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(ProviderError::Corrupt("truncated percent-escape".into()));
            }
            let hex = |byte: u8| match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            };
            let Some(hi) = hex(bytes[index + 1]) else {
                return Err(ProviderError::Corrupt("bad percent-escape".into()));
            };
            let Some(lo) = hex(bytes[index + 2]) else {
                return Err(ProviderError::Corrupt("bad percent-escape".into()));
            };
            out.push((hi << 4) | lo);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ProviderError::Corrupt("buffer URI is not UTF-8".into()))
}

fn decode_base64(input: &str) -> Result<Vec<u8>, ProviderError> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let filtered: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if !filtered.len().is_multiple_of(4) {
        return Err(ProviderError::Corrupt(
            "base64 length is not a multiple of 4".into(),
        ));
    }
    let mut out = Vec::with_capacity(filtered.len() / 4 * 3);
    for chunk in filtered.chunks(4) {
        let padding = chunk.iter().rev().take_while(|byte| **byte == b'=').count();
        if padding > 2 || chunk[..4 - padding].contains(&b'=') {
            return Err(ProviderError::Corrupt("base64 padding is misplaced".into()));
        }
        let mut bits = 0u32;
        for (place, byte) in chunk.iter().enumerate() {
            if *byte == b'=' {
                continue;
            }
            let Some(digit) = value(*byte) else {
                return Err(ProviderError::Corrupt("base64 digit is not valid".into()));
            };
            bits |= u32::from(digit) << (18 - place * 6);
        }
        let count = 3 - padding;
        for shift in 0..count {
            let byte =
                u8::try_from((bits >> (16 - shift * 8)) & 0xff).expect("eight bits fit in a byte");
            out.push(byte);
        }
    }
    if out.len() > MAX_DATA_URI {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_names_normalise_and_hostile_uris_fail() {
        assert_eq!(
            classify_buffer_uri("./cube.bin").unwrap(),
            ExternalBuffer::Relative("cube.bin".into())
        );
        assert_eq!(
            classify_buffer_uri("tex/%63ube.bin").unwrap(),
            ExternalBuffer::Relative("tex/cube.bin".into())
        );
        for uri in [
            "../escape.bin",
            "/etc/passwd",
            "file:///etc/passwd",
            "FILE:///tmp/x",
            "http://example/a.bin",
            "https://example/a.bin",
            "..%2Fsecret.bin",
            "%2E%2E/secret.bin",
            "a\\b.bin",
            "",
            "./.",
            "foo/../../etc/passwd",
            "bad%2",
            "bad%ZZ",
            "bad%2Z",
            "%FF.bin",
            "a!b:c",
            "nul\0byte.bin",
        ] {
            assert!(
                classify_buffer_uri(uri).is_err(),
                "{uri} should be rejected"
            );
        }
        assert!(classify_buffer_uri(&"a".repeat(2000)).is_err());
        assert_eq!(
            classify_buffer_uri("%41.bin").unwrap(),
            ExternalBuffer::Relative("A.bin".into())
        );
    }

    #[test]
    fn data_uris_decode_until_the_budget() {
        assert_eq!(
            classify_buffer_uri("DATA:application/octet-stream;base64,AQID").unwrap(),
            ExternalBuffer::Inline(vec![1, 2, 3])
        );
        assert_eq!(
            classify_buffer_uri("data:;base64,AQ==").unwrap(),
            ExternalBuffer::Inline(vec![1])
        );
        assert_eq!(
            classify_buffer_uri("data:;base64,AQI=").unwrap(),
            ExternalBuffer::Inline(vec![1, 2])
        );
        assert_eq!(
            classify_buffer_uri("data:;base64,AQ ID").unwrap(),
            ExternalBuffer::Inline(vec![1, 2, 3])
        );
        // Inline payloads over MAX_URI_CHARS (1024) but under MAX_DATA_URI still decode.
        let medium = format!(
            "data:application/octet-stream;base64,{}",
            "AAAA".repeat(400)
        );
        assert_eq!(
            classify_buffer_uri(&medium).unwrap(),
            ExternalBuffer::Inline(vec![0; 1200])
        );
        for bad in [
            "data:text/plain,hello",
            "data:text/plain;base64",
            "data:;base64,ABC",
            "data:;base64,A=AA",
            "data:;base64,A=== ",
            "data:;base64,A!AA",
        ] {
            assert!(classify_buffer_uri(bad).is_err(), "{bad} should fail");
        }
        let just_over = format!(
            "data:application/octet-stream;base64,{}",
            "AAAA".repeat(MAX_DATA_URI / 3 + 2)
        );
        assert_eq!(
            classify_buffer_uri(&just_over),
            Err(ProviderError::LimitExceeded(Limit::ReadBytes))
        );
        let huge = format!(
            "data:application/octet-stream;base64,{}",
            "A".repeat(MAX_DATA_URI * 2)
        );
        assert_eq!(
            classify_buffer_uri(&huge),
            Err(ProviderError::LimitExceeded(Limit::ReadBytes))
        );
    }

    #[test]
    fn ticks_outside_the_viewport_budget_are_rejected() {
        let ok = SceneTick {
            dt_ms: 16,
            viewport_w: 64,
            viewport_h: 64,
            ..SceneTick::default()
        };
        assert!(ok.is_bounded());
        assert!(
            !SceneTick {
                viewport_w: 0,
                ..ok
            }
            .is_bounded()
        );
        assert!(
            !SceneTick {
                viewport_w: 800,
                ..ok
            }
            .is_bounded()
        );
        assert!(
            !SceneTick {
                dt_ms: 20_000,
                ..ok
            }
            .is_bounded()
        );
        assert!(!SceneTick { zoom: 5_000, ..ok }.is_bounded());
    }
}
