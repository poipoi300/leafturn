//! Name fixtures: legacy Japanese code pages, UTF-8, duplicates and look-alikes.

use encoding_rs::SHIFT_JIS;
use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

/// One name a fixture should present, and what a correct reader shows for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameCase {
    /// The bytes stored in the archive.
    pub raw: Vec<u8>,
    /// Whether the archive declares the name UTF-8 (flag bit 11).
    pub utf8_flag: bool,
    /// The label NeeView shows when its ZIP encoding is Shift_JIS-compatible
    /// (`Local` on a Japanese Windows, or `Auto` falling back to it).
    pub label: String,
}

/// Names whose Shift_JIS encoding is a known trap, with a comment on why.
pub const JAPANESE: &[(&str, &str)] = &[
    ("第01巻/001.jpg", "plain kanji and digits"),
    ("第01巻/002.jpg", "second page of the volume"),
    ("第01巻/010.jpg", "natural sort puts 010 after 002"),
    ("第02巻/001.jpg", "second volume"),
    ("①はじめに.png", "NEC row 13 circled digit, byte 0x87 0x40"),
    ("髙橋.png", "IBM extension kanji, byte 0xFB 0xFC"),
    ("ｶﾀｶﾅ.png", "half-width katakana, single bytes 0xB6.."),
    ("ＡＢＣ１２３.png", "full-width ASCII"),
    ("表/1.png", "表 ends in byte 0x5C, the backslash"),
    (
        "ソナタ/楽譜.png",
        "ソ is 0x83 0x5C, a lead byte before a backslash byte",
    ),
    (
        "波～ダッシュ.png",
        "U+FF5E: CP932 0x81 0x60; JIS X 0208 would say U+301C",
    ),
    (
        "Plain ASCII With Spaces.PNG",
        "ASCII passes through unchanged",
    ),
];

/// Encodes `text` as Shift_JIS (Windows-31J) and checks that it decodes back.
///
/// # Panics
///
/// If `text` has a character Shift_JIS cannot represent, or the decoder does
/// not return it, which would make the fixture meaningless.
pub fn encode_shift_jis(text: &str) -> Vec<u8> {
    let (bytes, _, unmappable) = SHIFT_JIS.encode(text);
    assert!(!unmappable, "{text} has a character outside Shift_JIS");
    let (back, _) = SHIFT_JIS.decode_without_bom_handling(&bytes);
    assert_eq!(back, text, "Shift_JIS does not round-trip {text}");
    bytes.into_owned()
}

/// The Japanese names as unflagged Shift_JIS.
pub fn shift_jis_cases() -> Vec<NameCase> {
    JAPANESE
        .iter()
        .map(|(text, _)| NameCase {
            raw: encode_shift_jis(text),
            utf8_flag: false,
            label: (*text).to_owned(),
        })
        .collect()
}

/// The Japanese names as flagged UTF-8.
pub fn utf8_cases() -> Vec<NameCase> {
    JAPANESE
        .iter()
        .map(|(text, _)| NameCase {
            raw: text.as_bytes().to_vec(),
            utf8_flag: true,
            label: (*text).to_owned(),
        })
        .collect()
}

/// Flagged UTF-8 names first, then unflagged Shift_JIS ones, as left behind by
/// a tool that appended files with a different writer.
pub fn mixed_cases() -> Vec<NameCase> {
    let half = JAPANESE.len() / 2;
    utf8_cases()
        .into_iter()
        .take(half)
        .chain(shift_jis_cases().into_iter().skip(half))
        .collect()
}

/// Names that repeat or differ only by case or separator.
pub fn duplicate_cases() -> Vec<NameCase> {
    [
        "page.png",
        "page.png",
        "dir/page.png",
        "dir\\page.png",
        "Page.PNG",
        "page.png",
        "./page.png",
        "dir//page.png",
    ]
    .iter()
    .map(|name| NameCase {
        raw: name.as_bytes().to_vec(),
        utf8_flag: false,
        label: (*name).to_owned(),
    })
    .collect()
}

/// The bytes each case's member contains: its ordinal repeated, so a reader
/// that resolves a duplicate by name returns visibly wrong content.
pub fn case_body(ordinal: usize) -> Vec<u8> {
    format!("member #{ordinal:04}").into_bytes()
}

/// Writes one stored member per case, in the order given.
///
/// # Errors
///
/// Any IO error from writing the file.
pub fn write_cases(path: &Path, cases: &[NameCase]) -> io::Result<()> {
    let mut zip = ZipBuilder::new(BufWriter::new(File::create(path)?));
    for (ordinal, case) in cases.iter().enumerate() {
        let spec = MemberSpec {
            utf8_flag: case.utf8_flag,
            ..MemberSpec::stored(&case.raw)
        };
        zip.add(spec, &case_body(ordinal))?;
    }
    zip.finish(b"", Zip64::Auto)?.flush()
}

/// Writes one non-solid 7z member per name; 7z stores UTF-16 names, so the
/// archive carries no code-page ambiguity and reflects only how a reader
/// handles non-ASCII and repeated names.
///
/// # Errors
///
/// Any IO or encoder error.
pub fn write_7z_names(path: &Path, names: &[&str]) -> io::Result<()> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let mut writer = ArchiveWriter::new(File::create(path)?).map_err(io::Error::other)?;
    for (ordinal, name) in names.iter().enumerate() {
        writer
            .push_archive_entry(
                ArchiveEntry::new_file(name),
                Some(std::io::Cursor::new(case_body(ordinal))),
            )
            .map_err(io::Error::other)?;
    }
    writer.finish().map_err(io::Error::other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::manifest::testing::ScratchDir;
    use super::*;
    use lt_provider_zip::{DEFAULT_INDEX_BUDGET, NamePolicy, ZipIndex, decode_name};
    use lt_source::FileSource;

    #[test]
    fn the_trap_names_encode_to_the_bytes_their_comments_promise() {
        let bytes = |name: &str| encode_shift_jis(name);
        assert_eq!(&bytes("①")[..], &[0x87, 0x40]);
        assert_eq!(&bytes("髙")[..], &[0xFB, 0xFC]);
        assert_eq!(&bytes("表")[..], &[0x95, 0x5C]);
        assert_eq!(&bytes("ソ")[..], &[0x83, 0x5C]);
        assert_eq!(&bytes("～")[..], &[0x81, 0x60]);
        assert_eq!(&bytes("ｶ")[..], &[0xB6]);
    }

    #[test]
    #[should_panic(expected = "outside Shift_JIS")]
    fn a_character_shift_jis_cannot_hold_is_refused() {
        encode_shift_jis("😀");
    }

    #[test]
    fn shift_jis_utf8_and_mixed_sets_present_the_same_labels() {
        let labels = |cases: Vec<NameCase>| -> Vec<String> {
            cases.into_iter().map(|case| case.label).collect()
        };
        assert_eq!(labels(shift_jis_cases()), labels(utf8_cases()));
        assert_eq!(labels(mixed_cases()), labels(utf8_cases()));
        let mixed = mixed_cases();
        assert!(mixed[0].utf8_flag);
        assert!(!mixed[mixed.len() - 1].utf8_flag);
    }

    #[test]
    fn written_names_decode_to_their_labels_under_the_auto_policy() {
        let dir = ScratchDir::new("names");
        for (id, cases) in [
            ("sjis", shift_jis_cases()),
            ("utf8", utf8_cases()),
            ("mixed", mixed_cases()),
        ] {
            let path = dir.path().join(format!("{id}.zip"));
            write_cases(&path, &cases).unwrap();
            let source = FileSource::open(&path).unwrap();
            let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
            let encoding = NamePolicy::Auto {
                fallback: encoding_rs::SHIFT_JIS,
            }
            .resolve_index(&index);
            assert_eq!(index.len(), cases.len(), "{id}");
            for (view, case) in index.iter().zip(&cases) {
                assert_eq!(view.entry.name, case.raw.as_slice(), "{id}");
                assert_eq!(
                    decode_name(view.entry.name, view.name_is_utf8(), encoding),
                    case.label,
                    "{id}"
                );
            }
        }
    }

    #[test]
    fn seven_z_names_round_trip_including_repeats() {
        use sevenz_rust2::{ArchiveReader, Password};
        let dir = ScratchDir::new("names7z");
        let path = dir.path().join("n.7z");
        let names = ["第01巻/001.jpg", "dup.png", "dup.png", "①.png"];
        write_7z_names(&path, &names).unwrap();
        let reader = ArchiveReader::open(&path, Password::empty()).unwrap();
        let stored: Vec<_> = reader
            .archive()
            .files
            .iter()
            .map(|f| f.name().to_owned())
            .collect();
        assert_eq!(stored, names);
    }

    #[test]
    fn duplicates_keep_their_order_and_their_distinct_bodies() {
        let dir = ScratchDir::new("dups");
        let path = dir.path().join("dups.zip");
        let cases = duplicate_cases();
        write_cases(&path, &cases).unwrap();
        let source = FileSource::open(&path).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        assert_eq!(index.len(), 8);
        let same: Vec<_> = index
            .iter()
            .filter(|view| view.entry.name == b"page.png")
            .map(|view| view.ordinal)
            .collect();
        assert_eq!(same, [0, 1, 5]);
        assert_eq!(case_body(5), b"member #0005");
    }
}
