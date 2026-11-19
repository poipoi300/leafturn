use crate::index::ZipIndex;
use encoding_rs::Encoding;
use std::borrow::Cow;

/// How names without the UTF-8 flag are decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameEncoding {
    /// UTF-8.
    Utf8,
    /// A legacy code page such as Shift_JIS (Windows-31J) or windows-1252.
    Legacy(&'static Encoding),
}

/// The user's choice among NeeView's `Local`, `UTF8` and `Auto` name settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamePolicy {
    /// Decode unflagged names as UTF-8 (NeeView `UTF8`).
    Utf8,
    /// Decode unflagged names with a fixed code page (NeeView `Local`, where
    /// "local" was the Windows ANSI code page; here it is explicit).
    Legacy(&'static Encoding),
    /// Use UTF-8 when every unflagged name is valid UTF-8, otherwise the
    /// fallback code page for all of them (NeeView `Auto`).
    Auto {
        /// The code page used when some unflagged name is not UTF-8.
        fallback: &'static Encoding,
    },
}

impl NamePolicy {
    /// Chooses the encoding for the archive whose names are `(utf8_flag, raw_name)`.
    ///
    /// NeeView's `Auto` accepts some byte sequences UTF-8 forbids (overlong
    /// forms, surrogates); this check is strict, so such names fall back to
    /// the legacy code page instead of decoding to garbage.
    pub fn resolve<'a>(self, names: impl IntoIterator<Item = (bool, &'a [u8])>) -> NameEncoding {
        match self {
            Self::Utf8 => NameEncoding::Utf8,
            Self::Legacy(encoding) => NameEncoding::Legacy(encoding),
            Self::Auto { fallback } => {
                let all_utf8 = names
                    .into_iter()
                    .all(|(flagged, raw)| flagged || std::str::from_utf8(raw).is_ok());
                if all_utf8 {
                    NameEncoding::Utf8
                } else {
                    NameEncoding::Legacy(fallback)
                }
            }
        }
    }

    /// [`Self::resolve`] over every entry of `index`.
    pub fn resolve_index(self, index: &ZipIndex) -> NameEncoding {
        self.resolve(
            index
                .iter()
                .map(|entry| (entry.name_is_utf8(), entry.entry.name)),
        )
    }
}

/// Decodes a stored name to a display label.
///
/// Flagged names are always UTF-8. Invalid sequences become U+FFFD: the label
/// is for people, and identity stays with the raw bytes.
pub fn decode_name(raw: &[u8], utf8_flag: bool, encoding: NameEncoding) -> Cow<'_, str> {
    match encoding {
        NameEncoding::Legacy(legacy) if !utf8_flag => legacy.decode_without_bom_handling(raw).0,
        _ => String::from_utf8_lossy(raw),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::{SHIFT_JIS, WINDOWS_1252};

    /// "画像" in Shift_JIS.
    const SJIS_NAME: &[u8] = &[0x89, 0xE6, 0x91, 0x9C];

    #[test]
    fn shift_jis_bytes_decode_with_a_legacy_policy() {
        let encoding = NamePolicy::Legacy(SHIFT_JIS).resolve([(false, SJIS_NAME)]);
        assert_eq!(encoding, NameEncoding::Legacy(SHIFT_JIS));
        assert_eq!(decode_name(SJIS_NAME, false, encoding), "画像");
    }

    #[test]
    fn a_utf8_flag_overrides_the_legacy_code_page() {
        let encoding = NameEncoding::Legacy(SHIFT_JIS);
        assert_eq!(decode_name("画像".as_bytes(), true, encoding), "画像");
    }

    #[test]
    fn utf8_policy_replaces_invalid_bytes_and_keeps_valid_ones() {
        let label = decode_name(SJIS_NAME, false, NameEncoding::Utf8);
        assert!(label.contains('\u{FFFD}'));
        assert_eq!(
            decode_name(b"page.png", false, NameEncoding::Utf8),
            "page.png"
        );
    }

    #[test]
    fn auto_picks_utf8_only_when_every_unflagged_name_is_valid() {
        let policy = NamePolicy::Auto {
            fallback: SHIFT_JIS,
        };
        let valid = [
            (false, "漫画/1.png".as_bytes()),
            (false, b"2.png".as_slice()),
        ];
        assert_eq!(policy.resolve(valid), NameEncoding::Utf8);
        let mixed = [(false, "漫画/1.png".as_bytes()), (false, SJIS_NAME)];
        assert_eq!(policy.resolve(mixed), NameEncoding::Legacy(SHIFT_JIS));
    }

    #[test]
    fn auto_ignores_flagged_names_when_deciding() {
        let policy = NamePolicy::Auto {
            fallback: WINDOWS_1252,
        };
        let flagged_garbage = [(true, SJIS_NAME), (false, b"a.png".as_slice())];
        assert_eq!(policy.resolve(flagged_garbage), NameEncoding::Utf8);
    }

    #[test]
    fn auto_rejects_overlong_utf8_that_upstream_accepts() {
        let overlong: &[u8] = &[0xC0, 0x80];
        let policy = NamePolicy::Auto {
            fallback: SHIFT_JIS,
        };
        assert_eq!(
            policy.resolve([(false, overlong)]),
            NameEncoding::Legacy(SHIFT_JIS)
        );
    }

    #[test]
    fn explicit_policies_ignore_the_names() {
        assert_eq!(
            NamePolicy::Utf8.resolve([(false, SJIS_NAME)]),
            NameEncoding::Utf8
        );
    }
}
