//! Embedded rasters cut to what resvg's decoders draw from (RFC 163).
//!
//! resvg draws an embedded raster's pixels and nothing else, yet its
//! decoders keep metadata whole while they decode: png 0.17 buffers every
//! ancillary chunk and keeps text as strings, zune-jpeg 0.5 keeps every ICC
//! profile chunk and the last EXIF, XMP and IPTC segment, and gif 0.14 keeps
//! XMP and ICC application extensions. None of that is priced, so it is
//! dropped before usvg keeps the image.

use std::sync::Arc;

/// The chunks png 0.17 draws from, with the longest a valid one is:
/// `IHDR` holds 13 bytes, `PLTE` 256 colours and `tRNS` an alpha a colour.
const PNG_KEPT: [(&[u8; 4], Option<usize>); 5] = [
    (b"IHDR", Some(13)),
    (b"PLTE", Some(3 * 256)),
    (b"tRNS", Some(256)),
    (b"IDAT", None),
    (b"IEND", None),
];

/// A PNG cut to the chunks png 0.17 draws from, up to its end; a kept chunk
/// the data cuts short stays cut short, for png to refuse as before. `None`
/// for one png would refuse after holding more than its pixels: a header,
/// palette or transparency longer than a valid one, or a critical chunk png
/// does not know. The data is returned as it came when nothing is cut.
pub(super) fn png(data: Arc<Vec<u8>>) -> Option<Arc<Vec<u8>>> {
    let mut kept = data.get(..8)?.to_vec();
    let mut at = 8;
    while let Some(header) = data.get(at..at + 8) {
        let length = usize::try_from(u32::from_be_bytes(header[..4].try_into().ok()?)).ok()?;
        let kind = &header[4..];
        let end = at.saturating_add(length).saturating_add(12).min(data.len());
        let chunk = &data[at..end];
        match PNG_KEPT.iter().find(|(name, _)| name.as_slice() == kind) {
            Some((_, Some(longest))) if length > *longest => return None,
            Some(_) => kept.extend_from_slice(chunk),
            // A critical chunk's name starts with a capital.
            None if kind[0].is_ascii_uppercase() => return None,
            None => {}
        }
        at = end;
        if kind == b"IEND" {
            break;
        }
    }
    Some(if kept.len() == data.len() {
        data
    } else {
        Arc::new(kept)
    })
}

/// A JPEG without the segments zune-jpeg 0.5 copies: APP1 (EXIF, XMP),
/// APP2 (ICC profile chunks) and APP13 (IPTC), wherever a marker may stand,
/// before a frame or between scans. Entropy-coded data, and whatever
/// follows a marker the data cuts short, is copied as it is. `None` for a
/// segment shorter than its own length field, which zune-jpeg refuses. The
/// data is returned as it came when nothing is cut.
pub(super) fn jpeg(data: Arc<Vec<u8>>) -> Option<Arc<Vec<u8>>> {
    let mut kept = Vec::new();
    let mut copied = 0;
    // After the start of image.
    let mut at = 2;
    while let Some(&[byte, marker]) = data.get(at..at + 2) {
        if byte != 0xff {
            // Entropy-coded data.
            at += 1;
            continue;
        }
        match marker {
            // Fill bytes before a marker.
            0xff => at += 1,
            // A stuffed byte in entropy-coded data, a restart marker, and
            // the markers that stand alone.
            0x00 | 0x01 | 0xd0..=0xd8 => at += 2,
            // The end of the image.
            0xd9 => break,
            _ => {
                let Some(&[high, low]) = data.get(at + 2..at + 4) else {
                    break;
                };
                let length = usize::from(u16::from_be_bytes([high, low]));
                if length < 2 {
                    return None;
                }
                let end = at + 2 + length;
                if matches!(marker, 0xe1 | 0xe2 | 0xed) {
                    kept.extend_from_slice(&data[copied..at]);
                    copied = end.min(data.len());
                }
                at = end;
            }
        }
    }
    if copied == 0 {
        return Some(data);
    }
    kept.extend_from_slice(&data[copied..]);
    Some(Arc::new(kept))
}

/// A GIF without the application extensions before its first image, which
/// gif 0.14 reads while it reads the header and keeps whole when they hold
/// XMP or an ICC profile; resvg decodes the first frame alone. `None` for
/// one that ends before its first image. The data is returned as it came
/// when nothing is cut.
pub(super) fn gif(data: Arc<Vec<u8>>) -> Option<Arc<Vec<u8>>> {
    let flags = *data.get(10)?;
    // The header, the logical screen and its colour table.
    let mut at = 13
        + if flags & 0x80 == 0 {
            0
        } else {
            3 << ((flags & 7) + 1)
        };
    let mut kept = Vec::new();
    let mut copied = 0;
    while *data.get(at)? == 0x21 {
        let label = *data.get(at + 1)?;
        let end = sub_blocks_end(&data, at + 2)?;
        if label == 0xff {
            kept.extend_from_slice(&data[copied..at]);
            copied = end;
        }
        at = end;
    }
    if copied == 0 {
        return Some(data);
    }
    kept.extend_from_slice(&data[copied..]);
    Some(Arc::new(kept))
}

/// Where a chain of GIF sub-blocks starting at `at` ends, after its empty
/// block.
fn sub_blocks_end(data: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let size = usize::from(*data.get(at)?);
        at += 1 + size;
        if size == 0 {
            return Some(at);
        }
    }
}

#[cfg(test)]
mod tests;
