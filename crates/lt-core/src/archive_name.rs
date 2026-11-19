//! Archive member names are data, never paths (PLAN §4.5).
//!
//! A member name comes from an untrusted archive and can hold anything: `..`,
//! drive prefixes, device names, control characters, invalid UTF-8 made lossy
//! by the format layer. Two rules keep it away from the file system:
//!
//! * **Spooling** never uses the name. [`spool_file_name`] derives the on-disk
//!   name from the entry ordinal, plus a vetted extension decoders may sniff.
//! * **Export** sanitises the name again, whatever happened earlier.
//!   [`sanitize_export_path`] turns a member name into a relative path of safe
//!   components or rejects it with a typed [`NameError`].
//!
//! Everything here is pure `std` and platform-independent: the result is the
//! same on Linux, macOS and Windows, and is safe on all three, so an archive
//! exported on one system is valid when copied to another.
//!
//! # Export policy
//!
//! Input is split on `/` and `\` and checked in this order: NUL, a leading
//! separator, then each component in path order.
//!
//! | Input | Result |
//! | --- | --- |
//! | NUL anywhere | [`NameError::Nul`] |
//! | leading `/` or `\` (rooted, UNC, `\\?\`) | [`NameError::Absolute`] |
//! | first component starts with an ASCII letter and `:` (`C:`, `C:x`) | [`NameError::DrivePrefix`] |
//! | component `..` | [`NameError::ParentComponent`] |
//! | empty or `.` component | dropped |
//! | nothing left | [`NameError::Empty`] |
//! | control character, or any of `< > : " \| ? *` | replaced with `_` |
//! | trailing dots and spaces | stripped; a component left empty becomes `_` |
//! | Windows device name (`CON`, `PRN`, `AUX`, `NUL`, `COM0`-`COM9`, `LPT0`-`LPT9`, also `COM¹`-`COM³`, `LPT¹`-`LPT³`), compared case-insensitively on the part before the first `.` with trailing spaces ignored | `_` prefixed (`con.txt` becomes `_con.txt`) |
//! | component over 255 UTF-8 bytes | cut on a character boundary; an extension of at most 16 bytes (`.` included, not at the start) is kept |
//! | whole path over 1024 UTF-8 bytes, separators included | [`NameError::PathTooLong`] |
//!
//! Rejection is for names that cannot be exported as meant. Rewriting is for
//! names that only use characters some platform dislikes. The output is a
//! fixed point: sanitising a [`SafeExportPath`] again returns it unchanged.
//!
//! Not handled: Unicode normalisation (NFC or NFD, which some file systems
//! apply to names), collisions between names that differ only in case or
//! normalisation, bidirectional and other format characters, and the platform
//! path limit once the path is joined to an export directory. This crate has
//! no dependencies, so callers that need these handle them.

use std::fmt;

/// Longest path component, in UTF-8 bytes. Common file systems allow 255.
const MAX_COMPONENT_BYTES: usize = 255;

/// Longest whole path, separators included, in UTF-8 bytes.
const MAX_PATH_BYTES: usize = 1024;

/// Longest extension, `.` included, that survives cutting an overlong component.
const MAX_PRESERVED_EXTENSION_BYTES: usize = 16;

/// Longest extension, `.` excluded, that [`spool_file_name`] keeps.
const MAX_SPOOL_EXTENSION_BYTES: usize = 8;

/// Why a member name cannot be exported as a relative path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameError {
    /// The name contains a NUL character.
    Nul,
    /// The name starts with `/` or `\`, which covers rooted and UNC paths.
    Absolute,
    /// The first component starts with a drive prefix such as `C:` or `C:x`.
    DrivePrefix,
    /// A component is `..`.
    ParentComponent,
    /// Nothing remains after dropping empty and `.` components.
    Empty,
    /// The sanitised path is longer than the 1024-byte cap.
    PathTooLong {
        /// Length of the sanitised path in UTF-8 bytes, separators included.
        bytes: usize,
    },
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nul => f.write_str("member name contains a NUL character"),
            Self::Absolute => f.write_str("member name is an absolute path"),
            Self::DrivePrefix => f.write_str("member name starts with a drive prefix"),
            Self::ParentComponent => f.write_str("member name has a `..` component"),
            Self::Empty => f.write_str("member name has no usable component"),
            Self::PathTooLong { bytes } => write!(
                f,
                "member path is {bytes} bytes long, over the {MAX_PATH_BYTES} byte limit"
            ),
        }
    }
}

impl std::error::Error for NameError {}

/// A relative export path whose components are safe on every platform.
///
/// Only [`sanitize_export_path`] builds one, so every component is non-empty,
/// at most 255 bytes, free of control characters, `/`, `\` and the characters
/// Windows forbids, not a device name, and has no trailing dot or space.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SafeExportPath {
    components: Vec<String>,
}

impl SafeExportPath {
    /// The components in order, at least one.
    pub fn components(&self) -> &[String] {
        &self.components
    }

    /// The components joined with `separator`, the target platform's choice.
    pub fn join(&self, separator: char) -> String {
        self.components.join(separator.encode_utf8(&mut [0; 4]))
    }
}

impl fmt::Display for SafeExportPath {
    /// Joins the components with `/`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.join('/'))
    }
}

/// The on-disk name for a spooled archive member.
///
/// That is the ordinal as 16 lower-case hex digits, then `.` and an extension
/// when the member name has a plain one: the text after the last `.` of its
/// last path component, if it is 1 to 8 ASCII letters and digits, lower-cased.
/// Any other extension is omitted, not cut. The member name contributes
/// nothing else, so no member name can escape the spool directory or collide
/// with a device name.
pub fn spool_file_name(ordinal: u64, member_name: &str) -> String {
    let last = member_name
        .rsplit_once(['/', '\\'])
        .map_or(member_name, |(_, last)| last);
    let extension = last
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .filter(|extension| {
            !extension.is_empty()
                && extension.len() <= MAX_SPOOL_EXTENSION_BYTES
                && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        });
    match extension {
        Some(extension) => format!("{ordinal:016x}.{}", extension.to_ascii_lowercase()),
        None => format!("{ordinal:016x}"),
    }
}

/// Turns an archive member name into a relative path that is safe to create
/// on Linux, macOS and Windows. The policy table is in the module docs.
///
/// Errors report the first problem found: NUL, then a leading separator, then
/// each component in path order. A path whose components are all rewritten
/// still succeeds, so callers that must keep names distinct have to compare
/// the results.
pub fn sanitize_export_path(member_name: &str) -> Result<SafeExportPath, NameError> {
    if member_name.contains('\0') {
        return Err(NameError::Nul);
    }
    if member_name.starts_with(['/', '\\']) {
        return Err(NameError::Absolute);
    }
    let mut components = Vec::new();
    for raw in member_name.split(['/', '\\']) {
        if raw.is_empty() || raw == "." {
            continue;
        }
        if components.is_empty() && has_drive_prefix(raw) {
            return Err(NameError::DrivePrefix);
        }
        if raw == ".." {
            return Err(NameError::ParentComponent);
        }
        components.push(sanitize_component(raw));
    }
    if components.is_empty() {
        return Err(NameError::Empty);
    }
    let bytes = components.iter().map(String::len).sum::<usize>() + components.len() - 1;
    if bytes > MAX_PATH_BYTES {
        return Err(NameError::PathTooLong { bytes });
    }
    Ok(SafeExportPath { components })
}

fn has_drive_prefix(component: &str) -> bool {
    let mut chars = component.chars();
    matches!((chars.next(), chars.next()), (Some(letter), Some(':')) if letter.is_ascii_alphabetic())
}

fn is_forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')
}

/// Rewrites one raw component, which is neither empty, `.` nor `..`.
fn sanitize_component(raw: &str) -> String {
    let neutralised: String = raw
        .chars()
        .map(|c| if is_forbidden(c) { '_' } else { c })
        .collect();
    let mut name = neutralised.trim_end_matches(['.', ' ']).to_owned();
    if name.is_empty() {
        name.push('_');
    }
    if name.len() > MAX_COMPONENT_BYTES {
        name = shorten(&name);
    }
    // Checked after cutting: a cut can leave "con" once its trailing spaces go.
    if is_reserved_device_name(&name) {
        name.insert(0, '_');
        if name.len() > MAX_COMPONENT_BYTES {
            name = shorten(&name);
        }
    }
    name
}

/// Cuts an overlong component to at most 255 bytes on a character boundary.
///
/// A trailing extension of at most 16 bytes is kept and the stem before it
/// loses the excess. The cut stem has its trailing dots and spaces removed
/// again, so the result keeps the invariants of an uncut component.
fn shorten(name: &str) -> String {
    let extension_start = name
        .rfind('.')
        .filter(|&dot| dot > 0 && name.len() - dot <= MAX_PRESERVED_EXTENSION_BYTES)
        .unwrap_or(name.len());
    let (stem, extension) = name.split_at(extension_start);
    let stem = &stem[..stem.floor_char_boundary(MAX_COMPONENT_BYTES - extension.len())];
    let mut shortened = format!("{}{extension}", stem.trim_end_matches(['.', ' ']));
    if shortened.is_empty() {
        shortened.push('_');
    }
    shortened
}

/// Whether Windows would open `component` as a legacy device.
///
/// Windows decides on the part before the first `.`, ignoring trailing
/// spaces and case, so `con.txt` and `Con .txt` are both the console.
fn is_reserved_device_name(component: &str) -> bool {
    let stem = component
        .split_once('.')
        .map_or(component, |(stem, _)| stem)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let Some(number) = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
    else {
        return false;
    };
    let mut chars = number.chars();
    matches!(
        (chars.next(), chars.next()),
        (Some('0'..='9' | '¹' | '²' | '³'), None)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sanitized(name: &str) -> String {
        let result = sanitize_export_path(name);
        assert!(result.is_ok(), "{name:?} was rejected: {result:?}");
        result.unwrap().to_string()
    }

    fn is_spool_name(name: &str) -> bool {
        let (stem, extension) = name
            .split_once('.')
            .map_or((name, None), |(s, e)| (s, Some(e)));
        stem.len() == 16
            && stem
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && extension.is_none_or(|e| {
                (1..=8).contains(&e.len())
                    && e.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
    }

    /// Everything the policy promises about one accepted path.
    fn assert_safe(path: &SafeExportPath, input: &str) {
        assert!(!path.components().is_empty(), "{input:?}");
        for component in path.components() {
            assert!(!component.is_empty(), "{input:?} gave an empty component");
            assert!(
                component.len() <= MAX_COMPONENT_BYTES,
                "{input:?} gave {component:?}"
            );
            assert!(
                !component
                    .chars()
                    .any(|c| is_forbidden(c) || c == '/' || c == '\\'),
                "{input:?} gave {component:?}"
            );
            assert!(
                !component.ends_with(['.', ' ']),
                "{input:?} gave {component:?}"
            );
            assert!(
                !is_reserved_device_name(component),
                "{input:?} gave {component:?}"
            );
            assert!(component != "." && component != "..", "{input:?}");
        }
        assert!(path.to_string().len() <= MAX_PATH_BYTES, "{input:?}");
        let again = sanitize_export_path(&path.to_string());
        assert_eq!(again.as_ref(), Ok(path), "{input:?} is not a fixed point");
    }

    // spool_file_name

    #[test]
    fn a_spool_name_is_the_ordinal_in_sixteen_hex_digits() {
        assert_eq!(spool_file_name(0, "x"), "0000000000000000");
        assert_eq!(spool_file_name(255, "x"), "00000000000000ff");
        assert_eq!(spool_file_name(u64::MAX, ""), "ffffffffffffffff");
    }

    #[test]
    fn a_spool_name_keeps_a_plain_lower_cased_extension_of_the_last_component() {
        assert_eq!(spool_file_name(1, "dir/Page.JPG"), "0000000000000001.jpg");
        assert_eq!(
            spool_file_name(1, "dir.d\\page.tar.gz"),
            "0000000000000001.gz"
        );
        assert_eq!(
            spool_file_name(1, "a.jpeg2000"),
            "0000000000000001.jpeg2000"
        );
        assert_eq!(spool_file_name(1, ".png"), "0000000000000001.png");
    }

    #[test]
    fn a_spool_name_omits_extensions_that_are_not_plain() {
        for name in [
            "noextension",
            "dir.d/noextension",
            "trailing.",
            "dir.jpg/",
            "dir.jpg\\",
            "long.abcdefghi",
            "space.j g",
            "space.jpg ",
            "dash.j-g",
            "unicode.jpé",
            "kanji.画像",
            "colon.jp:g",
            "../..",
        ] {
            assert_eq!(spool_file_name(7, name), "0000000000000007", "{name:?}");
        }
    }

    #[test]
    fn a_spool_name_never_contains_the_member_name() {
        for name in [
            "../../etc/passwd",
            "C:\\Windows\\system32\\cmd.exe",
            "CON.txt",
            "a\0b.jpg",
            "page 1.jpg",
            "ページ.png",
            "///",
        ] {
            let spool = spool_file_name(42, name);
            assert!(is_spool_name(&spool), "{name:?} gave {spool:?}");
            assert!(!spool.contains(['/', '\\', ':', ' ', '\0']));
        }
    }

    // sanitize_export_path: rejections

    #[test]
    fn parent_components_are_rejected_wherever_they_appear() {
        for name in [
            "..",
            "../x",
            "a/../../x",
            "a\\..\\x",
            "a/b/..",
            "./../x",
            "a/..\\x",
        ] {
            assert_eq!(
                sanitize_export_path(name),
                Err(NameError::ParentComponent),
                "{name:?}"
            );
        }
    }

    #[test]
    fn rooted_and_unc_names_are_rejected_as_absolute() {
        for name in [
            "/etc/passwd",
            "\\x",
            "//x",
            "\\\\srv\\share\\x",
            "\\\\?\\C:\\x",
            "/",
        ] {
            assert_eq!(
                sanitize_export_path(name),
                Err(NameError::Absolute),
                "{name:?}"
            );
        }
    }

    #[test]
    fn drive_prefixes_are_rejected_on_the_first_component_only() {
        for name in ["C:\\x", "C:x", "c:", "Z:/a", "C:", "./C:x", ".\\Z:"] {
            assert_eq!(
                sanitize_export_path(name),
                Err(NameError::DrivePrefix),
                "{name:?}"
            );
        }
        assert_eq!(sanitized("a/C:x"), "a/C_x");
        assert_eq!(sanitized("1:x"), "1_x");
        assert_eq!(sanitized("ab:x"), "ab_x");
        assert_eq!(sanitized("é:x"), "é_x");
    }

    #[test]
    fn nul_is_rejected_before_any_other_problem() {
        assert_eq!(sanitize_export_path("a\0b"), Err(NameError::Nul));
        assert_eq!(sanitize_export_path("\0"), Err(NameError::Nul));
        assert_eq!(sanitize_export_path("/a\0"), Err(NameError::Nul));
        assert_eq!(sanitize_export_path("../\0"), Err(NameError::Nul));
    }

    #[test]
    fn names_without_a_usable_component_are_rejected_as_empty() {
        for name in ["", ".", "./.", "./\\./", ".//."] {
            assert_eq!(
                sanitize_export_path(name),
                Err(NameError::Empty),
                "{name:?}"
            );
        }
    }

    #[test]
    fn the_first_problem_in_path_order_is_the_one_reported() {
        assert_eq!(sanitize_export_path("C:/.."), Err(NameError::DrivePrefix));
        assert_eq!(
            sanitize_export_path("a/../C:"),
            Err(NameError::ParentComponent)
        );
    }

    #[test]
    fn paths_over_the_total_cap_are_rejected_with_their_length() {
        let full = "x".repeat(255);
        let at_cap = format!("{full}/{full}/{full}/{}/y", "x".repeat(254));
        assert_eq!(at_cap.len(), 1024);
        assert_eq!(sanitized(&at_cap), at_cap);

        let over = format!("{full}/{full}/{full}/{full}/y");
        assert_eq!(
            sanitize_export_path(&over),
            Err(NameError::PathTooLong { bytes: 1025 })
        );
    }

    #[test]
    fn the_total_cap_counts_bytes_added_by_the_rewrite() {
        let full = "x".repeat(255);
        let fits = format!("{full}/{full}/{full}/{}/cox", "y".repeat(252));
        assert_eq!(fits.len(), 1024);
        assert_eq!(sanitized(&fits), fits);

        let renamed = format!("{full}/{full}/{full}/{}/con", "y".repeat(252));
        assert_eq!(
            sanitize_export_path(&renamed),
            Err(NameError::PathTooLong { bytes: 1025 })
        );
    }

    #[test]
    fn name_errors_describe_themselves() {
        assert_eq!(
            NameError::Nul.to_string(),
            "member name contains a NUL character"
        );
        assert_eq!(
            NameError::Absolute.to_string(),
            "member name is an absolute path"
        );
        assert_eq!(
            NameError::DrivePrefix.to_string(),
            "member name starts with a drive prefix"
        );
        assert_eq!(
            NameError::ParentComponent.to_string(),
            "member name has a `..` component"
        );
        assert_eq!(
            NameError::Empty.to_string(),
            "member name has no usable component"
        );
        assert_eq!(
            NameError::PathTooLong { bytes: 2000 }.to_string(),
            "member path is 2000 bytes long, over the 1024 byte limit"
        );
        let error: &dyn std::error::Error = &NameError::Empty;
        assert!(error.source().is_none());
    }

    // sanitize_export_path: accepted names

    #[test]
    fn ordinary_names_pass_unchanged() {
        for name in [
            "a.jpg",
            "dir/sub/page 001.png",
            "ページ/画像.png",
            ".hidden",
            "a b/c d",
            "…/x",
            "emoji😀.jpg",
        ] {
            assert_eq!(sanitized(name), name);
        }
    }

    #[test]
    fn separators_mix_and_redundant_parts_vanish() {
        assert_eq!(sanitized("a\\b/c"), "a/b/c");
        assert_eq!(sanitized("a//b\\\\c"), "a/b/c");
        assert_eq!(sanitized("./a/./b/"), "a/b");
        assert_eq!(sanitized("dir/"), "dir");
    }

    #[test]
    fn the_export_path_exposes_components_and_joins_with_any_separator() {
        let path = sanitize_export_path("a/b\\c").unwrap();
        assert_eq!(path.components(), ["a", "b", "c"]);
        assert_eq!(path.join('\\'), "a\\b\\c");
        assert_eq!(path.join('/'), "a/b/c");
        assert_eq!(path.join('é'), "aébéc");
        assert_eq!(path.to_string(), "a/b/c");
    }

    #[test]
    fn forbidden_and_control_characters_become_underscores() {
        assert_eq!(sanitized("a<b>c:d\"e|f?g*h"), "a_b_c_d_e_f_g_h");
        assert_eq!(sanitized("tab\there"), "tab_here");
        assert_eq!(sanitized("bell\u{7}x\u{1b}[0m"), "bell_x_[0m");
        assert_eq!(sanitized("del\u{7f}c1\u{85}\u{9f}"), "del_c1__");
        assert_eq!(sanitized("a\u{1f}b"), "a_b");
        assert_eq!(sanitized("line\nbreak\r"), "line_break_");
    }

    #[test]
    fn trailing_dots_and_spaces_are_stripped_from_every_component() {
        assert_eq!(sanitized("a. /b ../c..."), "a/b/c");
        assert_eq!(sanitized("name. . ."), "name");
        assert_eq!(sanitized("a .b"), "a .b");
        assert_eq!(sanitized(" lead"), " lead");
    }

    #[test]
    fn a_component_made_only_of_dots_and_spaces_becomes_an_underscore() {
        assert_eq!(sanitized("..."), "_");
        assert_eq!(sanitized(" "), "_");
        assert_eq!(sanitized(". ."), "_");
        assert_eq!(sanitized(".. "), "_");
        assert_eq!(sanitized("a/ /b"), "a/_/b");
        assert_eq!(sanitized("a/.../b"), "a/_/b");
    }

    #[test]
    fn a_component_made_only_of_forbidden_characters_is_all_underscores() {
        assert_eq!(sanitized("***"), "___");
        assert_eq!(sanitized(":"), "_");
    }

    #[test]
    fn windows_device_names_get_an_underscore_prefix() {
        for (name, expected) in [
            ("con", "_con"),
            ("CON", "_CON"),
            ("Prn", "_Prn"),
            ("aux", "_aux"),
            ("NUL", "_NUL"),
            ("CONIN$", "_CONIN$"),
            ("conout$.txt", "_conout$.txt"),
            ("COM1", "_COM1"),
            ("com9", "_com9"),
            ("COM0", "_COM0"),
            ("lpt1", "_lpt1"),
            ("LPT9", "_LPT9"),
            ("COM\u{b9}", "_COM\u{b9}"),
            ("lpt\u{b2}", "_lpt\u{b2}"),
            ("com\u{b3}.txt", "_com\u{b3}.txt"),
            ("con.txt", "_con.txt"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("con .txt", "_con .txt"),
            ("con . txt", "_con . txt"),
            ("aux.", "_aux"),
            ("nul ", "_nul"),
            ("dir/CON/file", "dir/_CON/file"),
            ("a/com1.log", "a/_com1.log"),
        ] {
            assert_eq!(sanitized(name), expected, "{name:?}");
        }
    }

    #[test]
    fn names_that_only_resemble_device_names_are_untouched() {
        for name in [
            "console",
            "con1",
            "com",
            "com10",
            "com1a",
            "lpt",
            "lpt11",
            "auxiliary",
            "nulls",
            "xcon",
            "_con",
            "com١",
            "con\u{FF21}",
            "comm1",
            "c.on",
        ] {
            assert_eq!(sanitized(name), name, "{name:?}");
        }
    }

    #[test]
    fn a_character_forbidden_inside_a_device_name_defeats_the_match() {
        assert_eq!(sanitized("con:"), "con_");
        assert_eq!(sanitized("co:n"), "co_n");
        assert_eq!(sanitized("con:txt"), "con_txt");
    }

    // sanitize_export_path: length

    #[test]
    fn overlong_components_are_cut_on_a_character_boundary() {
        let two_byte = format!("{}.jpg", "é".repeat(200));
        let cut = sanitized(&two_byte);
        assert_eq!(cut, format!("{}.jpg", "é".repeat(125)));
        assert_eq!(cut.len(), 254);

        let three_byte = "画".repeat(100);
        assert_eq!(sanitized(&three_byte), "画".repeat(85));

        let four_byte = "😀".repeat(70);
        assert_eq!(sanitized(&four_byte), "😀".repeat(63));

        assert_eq!(sanitized(&"é".repeat(128)), "é".repeat(127));
    }

    #[test]
    fn a_component_of_exactly_the_cap_is_kept_and_one_byte_over_is_cut() {
        let exact = "a".repeat(255);
        assert_eq!(sanitized(&exact), exact);
        assert_eq!(sanitized(&"a".repeat(256)), exact);
    }

    #[test]
    fn cutting_keeps_a_short_extension() {
        let name = format!("{}.tar.gz", "n".repeat(300));
        assert_eq!(sanitized(&name), format!("{}.gz", "n".repeat(252)));
        let sixteen = format!("{}.{}", "n".repeat(300), "e".repeat(15));
        assert_eq!(
            sanitized(&sixteen),
            format!("{}.{}", "n".repeat(239), "e".repeat(15))
        );
    }

    #[test]
    fn cutting_drops_an_extension_over_sixteen_bytes() {
        let seventeen = format!("{}.{}", "n".repeat(300), "e".repeat(16));
        assert_eq!(sanitized(&seventeen), "n".repeat(255));
        let leading_dot = format!(".{}", "h".repeat(300));
        assert_eq!(sanitized(&leading_dot), format!(".{}", "h".repeat(254)));
    }

    #[test]
    fn cutting_exposes_no_trailing_dot_or_space() {
        let on_a_space = format!("{} xyz", "a".repeat(254));
        assert_eq!(sanitized(&on_a_space), "a".repeat(254));
        let on_a_dot = format!("{}.{}", "a".repeat(254), "e".repeat(20));
        assert_eq!(sanitized(&on_a_dot), "a".repeat(254));
        let before_extension = format!("{}...{}.jpg", "a".repeat(250), "b".repeat(50));
        assert_eq!(
            sanitized(&before_extension),
            format!("{}.jpg", "a".repeat(250))
        );
    }

    #[test]
    fn a_cut_that_leaves_only_blanks_before_the_extension_keeps_the_extension() {
        let blank_stem = format!("{}.jpg", " ".repeat(300));
        assert_eq!(sanitized(&blank_stem), ".jpg");
        let all_blank = format!("{}x", " ".repeat(300));
        assert_eq!(sanitized(&all_blank), "_");
    }

    #[test]
    fn a_cut_that_leaves_a_device_name_is_renamed() {
        let name = format!("con{}x", " ".repeat(252));
        assert_eq!(name.len(), 256);
        assert_eq!(sanitized(&name), "_con");
    }

    #[test]
    fn the_prefix_added_to_a_device_name_is_cut_back_to_the_cap() {
        let name = format!("con{}.txt", " ".repeat(248));
        assert_eq!(name.len(), 255);
        assert_eq!(sanitized(&name), "_con.txt");
    }

    // sanitize_export_path: invariants

    #[test]
    fn sanitising_is_deterministic_and_idempotent() {
        for name in [
            "a/b",
            "CON/aux.txt/ x ",
            "...",
            "a<b>/c|d",
            "画像/ページ.png",
            "tab\t/ctrl\u{1}",
        ] {
            let first = sanitize_export_path(name);
            assert_eq!(first, sanitize_export_path(name), "{name:?}");
            assert_safe(&first.expect("every listed name is accepted"), name);
        }
    }

    #[test]
    fn every_scalar_value_below_u3000_sanitises_without_panicking_into_a_safe_path() {
        for value in 0..0x3000_u32 {
            let c = char::from_u32(value).expect("the range stops below the surrogate block");
            for input in [
                c.to_string(),
                format!("a{c}b"),
                format!("{c}{c}{c}"),
                format!("{c}.{c}"),
                format!("x/{c}"),
                format!("{c}/x"),
                format!("dir\\{c}.jpg"),
                format!("{c} "),
                format!("{c}:"),
                format!("con{c}"),
            ] {
                if let Ok(path) = sanitize_export_path(&input) {
                    assert_safe(&path, &input);
                }
                let spool = spool_file_name(u64::from(value), &input);
                assert!(is_spool_name(&spool), "{input:?} gave {spool:?}");
            }
        }
    }

    #[test]
    fn astral_and_format_characters_sanitise_into_safe_paths() {
        for c in [
            '\u{200b}',
            '\u{200e}',
            '\u{202e}',
            '\u{2028}',
            '\u{2029}',
            '\u{2066}',
            '\u{feff}',
            '\u{fffd}',
            '\u{ffff}',
            '\u{10000}',
            '\u{1f600}',
            '\u{e0001}',
            '\u{e0020}',
            '\u{10ffff}',
        ] {
            for input in [
                c.to_string(),
                format!("a{c}b/{c}"),
                format!("{c}.txt"),
                format!("{}{c}.png", "x".repeat(254)),
                c.to_string().repeat(400),
            ] {
                let path = sanitize_export_path(&input).unwrap();
                assert_safe(&path, &input);
            }
        }
    }

    #[test]
    fn bidirectional_format_characters_are_preserved_as_documented() {
        assert_eq!(sanitized("\u{202e}gpj.exe"), "\u{202e}gpj.exe");
    }
}
