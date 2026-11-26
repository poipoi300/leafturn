//! PDF text strings: bookmark titles arrive as UTF-16BE with a byte-order
//! mark, UTF-8 with a mark, or PDFDocEncoding (PDF 2.0, 7.9.2.2).

use lt_format_api::clamp_title;

const PDF_DOC_HIGH: [char; 33] = [
    '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}', '\u{2044}',
    '\u{2039}', '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}', '\u{201D}', '\u{2018}',
    '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}', '\u{0141}', '\u{0152}', '\u{0160}',
    '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}', '\u{0153}', '\u{0161}', '\u{017E}', '\u{FFFD}',
    '\u{20AC}',
];

const PDF_DOC_LOW: [char; 8] = [
    '\u{02D8}', '\u{02C7}', '\u{02C6}', '\u{02D9}', '\u{02DD}', '\u{02DB}', '\u{02DA}', '\u{02DC}',
];

fn pdf_doc(byte: u8) -> char {
    match byte {
        0x18..=0x1F => PDF_DOC_LOW[usize::from(byte - 0x18)],
        0x80..=0xA0 => PDF_DOC_HIGH[usize::from(byte - 0x80)],
        0xAD => '\u{FFFD}',
        _ => char::from(byte),
    }
}

/// Decodes a PDF text string and cuts it to the title bound. Control
/// characters become spaces, so a title is one line.
#[must_use]
pub fn text_string(bytes: &[u8]) -> String {
    let decoded: String = if let Some(body) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_be_bytes(pair));
        char::decode_utf16(units)
            .map(|unit| unit.unwrap_or('\u{FFFD}'))
            .collect()
    } else if let Some(body) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(body).into_owned()
    } else {
        bytes.iter().map(|&byte| pdf_doc(byte)).collect()
    };
    one_line(&decoded)
}

/// Makes already-decoded text a bookmark title: control characters become
/// spaces, the ends are trimmed and the length is bounded.
#[must_use]
pub fn one_line(text: &str) -> String {
    clamp_title(
        text.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .trim()
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_encodings_decode_to_the_same_text() {
        assert_eq!(text_string(b"\xFE\xFF\x00A\x7A\xE0"), "A章");
        assert_eq!(text_string("\u{FEFF}é章".as_bytes()), "é章");
        assert_eq!(text_string(b"\xEF\xBB\xBF\xC3\xA9"), "é");
        assert_eq!(text_string(b"Caf\xE9 \x84 \xA0"), "Café — €");
    }

    #[test]
    fn damaged_or_hostile_strings_still_decode_to_one_bounded_line() {
        assert_eq!(text_string(b"\xFE\xFF\xD8\x00\x00A"), "\u{FFFD}A");
        assert_eq!(text_string(b"\xFE\xFF\x00A\x00"), "A", "odd trailing byte");
        assert_eq!(text_string(b"a\nb\tc\x00d"), "a b c d");
        assert_eq!(text_string(b""), "");
        assert_eq!(text_string(&[0x9F, 0xAD, 0x19]), "\u{FFFD}\u{FFFD}\u{02C7}");
        assert!(text_string(&vec![b'x'; 1 << 20]).len() <= 1024);
    }
}
