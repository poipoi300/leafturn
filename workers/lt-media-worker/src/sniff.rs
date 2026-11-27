//! Recognising video containers from their first bytes, without a media
//! library and without IO, as `lt:format`'s `probe` requires.
//!
//! ISO BMFF is shared with still images (HEIF, AVIF) and audio (M4A), so its
//! major brand decides: image and audio brands are left to their providers.

use lt_format_api::{AccessClass, MediaClass, ProbeResult};

/// The score for a container whose signature leaves no doubt.
const CERTAIN: u8 = 90;

/// The score for an ISO BMFF file with an unknown brand: likely video, but a
/// more specific provider should win.
const LIKELY: u8 = 60;

/// ISO BMFF major brands of still images and image sequences.
const IMAGE_BRANDS: &[&[u8; 4]] = &[
    b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"msf1", b"avif", b"avis",
    b"jpeg", b"jpgs",
];

/// ISO BMFF major brands of audio and audiobooks.
const AUDIO_BRANDS: &[&[u8; 4]] = &[b"M4A ", b"M4B ", b"M4P ", b"F4A ", b"F4B "];

/// ISO BMFF major brands of video.
const VIDEO_BRANDS: &[&[u8; 4]] = &[
    b"isom", b"iso2", b"iso3", b"iso4", b"iso5", b"iso6", b"iso7", b"iso8", b"iso9", b"mp41",
    b"mp42", b"avc1", b"M4V ", b"M4VH", b"M4VP", b"qt  ", b"3gp4", b"3gp5", b"3gp6", b"3gp7",
    b"3g2a", b"dash", b"mmp4", b"MSNV", b"NDAS", b"f4v ", b"XAVC", b"crx ",
];

/// QuickTime atoms an old `.mov` may start with instead of `ftyp`.
const QUICKTIME_ATOMS: &[&[u8; 4]] = &[b"moov", b"mdat", b"wide", b"free", b"skip", b"pnot"];

/// The GUID that starts every ASF (WMV, WMA) file.
const ASF_HEADER: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];

/// The verdict for `head`; the name hint only breaks the tie for an MPEG
/// transport stream, whose signature is a repeated byte.
#[must_use]
pub fn probe(head: &[u8], name_hint: Option<&str>) -> ProbeResult {
    let score = iso_bmff(head)
        .or_else(|| matroska(head))
        .or_else(|| riff_avi(head))
        .or_else(|| head.starts_with(&ASF_HEADER).then_some(CERTAIN))
        .or_else(|| head.starts_with(b"FLV\x01").then_some(CERTAIN))
        .or_else(|| head.starts_with(&[0, 0, 1, 0xBA]).then_some(CERTAIN))
        .or_else(|| transport_stream(head, name_hint))
        .unwrap_or(0);
    if score == 0 {
        return ProbeResult::NOT_MINE;
    }
    ProbeResult {
        score,
        media: MediaClass::Video,
        access: AccessClass::Random,
    }
}

fn iso_bmff(head: &[u8]) -> Option<u8> {
    let kind = head.get(4..8)?;
    if kind == b"ftyp" {
        let brand: &[u8; 4] = head.get(8..12)?.try_into().ok()?;
        if IMAGE_BRANDS.contains(&brand) || AUDIO_BRANDS.contains(&brand) {
            return None;
        }
        return Some(if VIDEO_BRANDS.contains(&brand) {
            CERTAIN
        } else {
            LIKELY
        });
    }
    QUICKTIME_ATOMS
        .iter()
        .any(|atom| kind == atom.as_slice())
        .then_some(LIKELY)
}

/// Matroska and WebM share EBML; the document type follows within the
/// first few dozen bytes.
fn matroska(head: &[u8]) -> Option<u8> {
    if !head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return None;
    }
    let window = &head[..head.len().min(64)];
    let typed = |doc: &[u8]| window.windows(doc.len()).any(|bytes| bytes == doc);
    (typed(b"matroska") || typed(b"webm")).then_some(CERTAIN)
}

fn riff_avi(head: &[u8]) -> Option<u8> {
    (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI ".as_slice())).then_some(CERTAIN)
}

/// Three sync bytes 188 bytes apart make a transport stream; the `.ts`
/// family of names confirms it.
fn transport_stream(head: &[u8], name_hint: Option<&str>) -> Option<u8> {
    let synced = (0..3).all(|packet| head.get(packet * 188) == Some(&0x47));
    let named = name_hint
        .and_then(|name| name.rsplit_once('.'))
        .is_some_and(|(_, ext)| {
            ["ts", "m2ts", "mts", "tsv"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        });
    (synced && named).then_some(CERTAIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ftyp(brand: &[u8; 4]) -> Vec<u8> {
        let mut head = vec![0, 0, 0, 24];
        head.extend_from_slice(b"ftyp");
        head.extend_from_slice(brand);
        head.extend_from_slice(&[0; 12]);
        head
    }

    fn score(head: &[u8]) -> u8 {
        probe(head, None).score
    }

    #[test]
    fn iso_bmff_video_brands_are_mine_and_image_or_audio_brands_are_not() {
        let verdict = probe(&ftyp(b"isom"), Some("clip.mp4"));
        assert_eq!(verdict.score, CERTAIN);
        assert_eq!(verdict.media, MediaClass::Video);
        assert_eq!(verdict.access, AccessClass::Random);
        assert_eq!(score(&ftyp(b"qt  ")), CERTAIN);
        assert_eq!(score(&ftyp(b"zzzz")), LIKELY);
        assert_eq!(score(&ftyp(b"heic")), 0);
        assert_eq!(score(&ftyp(b"avif")), 0);
        assert_eq!(score(&ftyp(b"M4A ")), 0);
        assert_eq!(probe(&ftyp(b"mif1"), None), ProbeResult::NOT_MINE);
        let mut old_mov = vec![0, 0, 0, 8];
        old_mov.extend_from_slice(b"wide");
        assert_eq!(score(&old_mov), LIKELY);
        assert_eq!(score(b"\0\0\0\x08ftyp"), 0, "a cut-off brand");
    }

    #[test]
    fn matroska_and_webm_need_their_document_type() {
        let mut mkv = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x82, 0x88];
        mkv.extend_from_slice(b"matroska");
        assert_eq!(score(&mkv), CERTAIN);
        let mut webm = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x82, 0x84];
        webm.extend_from_slice(b"webm");
        assert_eq!(score(&webm), CERTAIN);
        assert_eq!(score(&[0x1A, 0x45, 0xDF, 0xA3, 0, 0, 0, 0]), 0);
    }

    #[test]
    fn riff_asf_flv_and_program_streams_are_recognised() {
        let mut avi = b"RIFF\0\0\0\0AVI LIST".to_vec();
        assert_eq!(score(&avi), CERTAIN);
        avi[8..12].copy_from_slice(b"WAVE");
        assert_eq!(score(&avi), 0, "a WAV file is not video");
        assert_eq!(score(&ASF_HEADER), CERTAIN);
        assert_eq!(score(b"FLV\x01\x05"), CERTAIN);
        assert_eq!(score(&[0, 0, 1, 0xBA, 0x44]), CERTAIN);
        assert_eq!(score(b"\x89PNG\r\n\x1a\n"), 0);
        assert_eq!(score(&[]), 0);
    }

    #[test]
    fn a_transport_stream_needs_its_sync_bytes_and_its_name() {
        let mut ts = vec![0_u8; 188 * 3];
        for packet in 0..3 {
            ts[packet * 188] = 0x47;
        }
        assert_eq!(probe(&ts, Some("show.m2ts")).score, CERTAIN);
        assert_eq!(probe(&ts, Some("SHOW.TS")).score, CERTAIN);
        assert_eq!(probe(&ts, Some("show.bin")).score, 0);
        assert_eq!(probe(&ts, None).score, 0);
        ts[188] = 0;
        assert_eq!(probe(&ts, Some("show.ts")).score, 0);
    }
}
