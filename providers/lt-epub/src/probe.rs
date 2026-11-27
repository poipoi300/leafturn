//! Pure EPUB container probe without I/O.
//!
//! Canonical EPUB containers (OCF §3.3) begin with an uncompressed `mimetype`
//! entry whose payload is `application/epub+zip`. Non-canonical EPUBs whose
//! entries were reordered or deflated still start with a ZIP local file header
//! (`PK\x03\x04`) and are recognised when the caller provides a `.epub` name
//! hint, so plain `.cbz` and `.zip` archives never collide with EPUB.

use lt_format_api::{AccessClass, MediaClass, ProbeResult};

const LOCAL_HEADER_MAGIC: [u8; 4] = *b"PK\x03\x04";
const LOCAL_HEADER_FIXED_LEN: usize = 30;
const EPUB_MIMETYPE: &[u8] = b"application/epub+zip";

/// Probe score for a canonical OCF EPUB with an uncompressed `mimetype` header.
///
/// Strictly higher than `ZipProvider`'s score (`100`) so the EPUB Wasm plugin
/// wins selection over the built-in ZIP reader without manual pinning.
pub const CANONICAL_SCORE: u8 = 150;

/// Probe score for a ZIP archive carrying a `.epub` name hint without a
/// canonical uncompressed leading `mimetype` header.
pub const HINTED_SCORE: u8 = 120;

/// Classifies the leading bytes of a candidate source without performing I/O.
#[must_use]
pub fn probe_epub(head: &[u8], name_hint: Option<&str>) -> ProbeResult {
    if !head.starts_with(&LOCAL_HEADER_MAGIC) {
        return ProbeResult::NOT_MINE;
    }

    if is_canonical_epub_header(head) {
        return ProbeResult {
            score: CANONICAL_SCORE,
            media: MediaClass::Archive,
            access: AccessClass::Random,
        };
    }

    if has_epub_extension(name_hint) {
        return ProbeResult {
            score: HINTED_SCORE,
            media: MediaClass::Archive,
            access: AccessClass::Random,
        };
    }

    ProbeResult::NOT_MINE
}

fn is_canonical_epub_header(head: &[u8]) -> bool {
    if head.len() < LOCAL_HEADER_FIXED_LEN {
        return false;
    }
    let flags = u16::from_le_bytes([head[6], head[7]]);
    let method = u16::from_le_bytes([head[8], head[9]]);
    let compressed_size = u32::from_le_bytes([head[18], head[19], head[20], head[21]]) as usize;
    let name_len = usize::from(u16::from_le_bytes([head[26], head[27]]));
    let extra_len = usize::from(u16::from_le_bytes([head[28], head[29]]));

    // OCF requires `mimetype` to be stored uncompressed and unencrypted.
    if method != 0 || (flags & 1) != 0 {
        return false;
    }

    let Some(name_end) = LOCAL_HEADER_FIXED_LEN.checked_add(name_len) else {
        return false;
    };
    let Some(name) = head.get(LOCAL_HEADER_FIXED_LEN..name_end) else {
        return false;
    };
    if name != b"mimetype" {
        return false;
    }

    let Some(data_start) = name_end.checked_add(extra_len) else {
        return false;
    };
    if (flags & (1 << 3)) != 0 && compressed_size == 0 {
        // Data-descriptor variant: check the stored prefix directly.
        return head
            .get(data_start..)
            .is_some_and(|tail| tail.starts_with(EPUB_MIMETYPE));
    }

    let Some(data_end) = data_start.checked_add(compressed_size) else {
        return false;
    };
    let Some(payload) = head.get(data_start..data_end) else {
        return false;
    };
    payload.trim_ascii() == EPUB_MIMETYPE
}

fn has_epub_extension(name_hint: Option<&str>) -> bool {
    let Some(name) = name_hint else {
        return false;
    };
    let file_name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let Some((_, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    ext.eq_ignore_ascii_case("epub")
}
