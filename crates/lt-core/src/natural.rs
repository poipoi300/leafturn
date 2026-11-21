//! Natural name ordering and page-name ordering, ported from NeeView 46.3.
//!
//! # Provenance
//!
//! Translated from NeeView, MIT licence, Copyright (c) 2016-2026 Ito Mitsuhiro
//! (nee, `neelabo`), upstream commit `686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa`:
//!
//! | Upstream file | Here |
//! | --- | --- |
//! | `NeeView/Text/NaturalComparer.cs` | [`compare_natural_with`], the kanji order table |
//! | `NeeView/Text/StringTokenParser.cs`, `StringToken.cs` | the private token iterator and number comparison |
//! | `NeeView/Text/StringNormalizeParser.cs`, `KanaEmbedded.cs` | the private `normalize` and its kana and width folding |
//! | `NeeView/Text/CharExtensions.cs` (`ToUpperFast`) | the frozen table in `natural/upper_case.rs` |
//! | `NeeView/Archiver/LoosePath.cs` (`Split`) | [`split_entry_path`] |
//! | `NeeView/Book/PageComparer.cs`, `BookPageSort.cs` | [`compare_entry_paths`] |
//!
//! This is upstream's managed `NaturalComparer` ("Natural" mode of
//! `NaturalSort`). Upstream's default "Native" mode calls Win32
//! `StrCmpLogicalW` on whole strings and is **not** implemented here.
//!
//! # Where this differs from upstream
//!
//! Upstream is not surrogate-aware, so everything works on UTF-16 code units
//! (`str::encode_utf16`), and an astral character is two units that fold and
//! compare independently.
//!
//! * **Win32 single-character collation.** Upstream decides a mismatch between
//!   two tokens' first characters with `StrCmpLogicalW` on one-character
//!   strings. That cannot be reproduced off Windows, so
//!   [`compare_natural_with`] takes it as a hook. [`compare_natural`] uses
//!   [`approximate_unit_collation`], an approximation that **must be checked
//!   against a Windows oracle** (Phase 0 spike F).
//! * **`CurrentCulture` comparisons.** Upstream also uses
//!   `string.Compare(.., CurrentCulture)` to compare two kanji (after mapping
//!   numerals to hiragana), and as the final tie-break between strings whose
//!   tokens are all equal. Both are replaced by UTF-16 code unit order, which
//!   is deterministic on every platform but not the culture's order.
//! * **Number overflow.** Upstream accumulates each digit run in a `long`,
//!   which wraps silently once a run exceeds `i64::MAX` (runs of up to 18
//!   digits are always safe). Here two digit runs are compared as digit strings
//!   after stripping leading zeros (length, then lexicographic). That is
//!   numerically identical wherever upstream does not wrap. Beyond it the
//!   result is the mathematically correct one, not upstream's wrapped one.
//! * **Equality shortcut.** Upstream's `ReferenceEquals` shortcut is a value
//!   comparison here. The result is the same because equal strings tokenise
//!   equally.
//! * **Dead branches.** The hiragana arms of upstream's dakuten and handakuten
//!   composition cannot run, because hiragana is folded to katakana first. They
//!   are omitted.
//! * **Entry splitting.** [`split_entry_path`] returns [`Cow`] items because
//!   upstream's UNC rule builds a new first token.
//! * **Not modelled.** `FolderSortOrder` (folders first or last), the
//!   descending modes, the other sort keys, and `ArchiveEntry.NormalizeEntryName`
//!   (which also trims trailing white space from the whole name).

use std::borrow::Cow;
use std::cmp::Ordering;

mod upper_case;

const DOT: u16 = 0x002E;
const ZERO: u16 = 0x0030;

/// Upstream's `'あ'`, the base that kanji numerals map onto for comparison.
const HIRAGANA_A: u16 = 0x3042;

/// Kanji numerals in ascending order: 〇零一壱二弐三参四肆五伍六陸七漆八捌九玖十拾什上前中下後.
///
/// Upstream's `_kanjiOrderMap` assigns each its index in this string, then
/// compares `'あ' + index`. `〇` (U+3007) is not a kanji by
/// upstream's `IsKanji`, so it never reaches this table's comparison.
const KANJI_ORDER: [u16; 28] = [
    0x3007, 0x96F6, 0x4E00, 0x58F1, 0x4E8C, 0x5F10, 0x4E09, 0x53C2, 0x56DB, 0x8086, 0x4E94, 0x4F0D,
    0x516D, 0x9678, 0x4E03, 0x6F06, 0x516B, 0x634C, 0x4E5D, 0x7396, 0x5341, 0x62FE, 0x4EC0, 0x4E0A,
    0x524D, 0x4E2D, 0x4E0B, 0x5F8C,
];

const HALF_WIDTH_KANA_FIRST: u16 = 0xFF61;
const HALF_WIDTH_KANA_LAST: u16 = 0xFF9F;

/// Full-width forms of U+FF61..=U+FF9F (`｡` to `ﾟ`), in that order:
/// 。「」、・ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン゛゜
const FULL_WIDTH_KANA: [u16; 63] = [
    0x3002, 0x300C, 0x300D, 0x3001, 0x30FB, 0x30F2, 0x30A1, 0x30A3, 0x30A5, 0x30A7, 0x30A9, 0x30E3,
    0x30E5, 0x30E7, 0x30C3, 0x30FC, 0x30A2, 0x30A4, 0x30A6, 0x30A8, 0x30AA, 0x30AB, 0x30AD, 0x30AF,
    0x30B1, 0x30B3, 0x30B5, 0x30B7, 0x30B9, 0x30BB, 0x30BD, 0x30BF, 0x30C1, 0x30C4, 0x30C6, 0x30C8,
    0x30CA, 0x30CB, 0x30CC, 0x30CD, 0x30CE, 0x30CF, 0x30D2, 0x30D5, 0x30D8, 0x30DB, 0x30DE, 0x30DF,
    0x30E0, 0x30E1, 0x30E2, 0x30E4, 0x30E6, 0x30E8, 0x30E9, 0x30EA, 0x30EB, 0x30EC, 0x30ED, 0x30EF,
    0x30F3, 0x309B, 0x309C,
];

/// Compares two names the way NeeView's managed `NaturalComparer` does, with
/// [`approximate_unit_collation`] standing in for Win32 `StrCmpLogicalW`.
///
/// Equal only when the strings are identical. Strings that differ only in
/// width, kana type, case or NUL units tie on every token and are ordered by
/// UTF-16 code unit.
pub fn compare_natural(a: &str, b: &str) -> Ordering {
    compare_natural_with(a, b, approximate_unit_collation)
}

/// [`compare_natural`] with an explicit single-unit collation.
///
/// Both names are folded (kana, width, case) and split into tokens: a digit run
/// optionally followed by `.` and further digit runs is one numeric token, and
/// every other UTF-16 unit is a token of its own. Tokens are compared in
/// order:
///
/// * two numeric tokens compare run by run by value, then by run count, then by
///   their folded text, so `01` sorts before `1` and `1` before `1.5`;
/// * otherwise, if the first units differ and both are kanji (U+3400..=U+4DBF,
///   U+4E00..=U+9FCF, U+F900..=U+FAFF), they compare by the kanji numeral
///   table, falling back to unit order;
/// * otherwise, if the first units differ, `single` decides.
///
/// A name with leftover tokens sorts after one without. When every token is
/// equal, the original strings compare by UTF-16 code unit order.
///
/// `single` stands for upstream's `StrCmpLogicalW(cx.ToString(), cy.ToString())`
/// and is only called with two different folded units. As upstream does, a
/// result of [`Ordering::Equal`] from `single` ends the whole comparison with
/// `Equal`, so a hook should return `Equal` only for units that are the same.
pub fn compare_natural_with(a: &str, b: &str, single: impl Fn(u16, u16) -> Ordering) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    compare_tokens(&normalize(a), &normalize(b), &single)
        .unwrap_or_else(|| a.encode_utf16().cmp(b.encode_utf16()))
}

/// A deterministic stand-in for `StrCmpLogicalW` on two one-unit strings.
///
/// Units order by class, then by UTF-16 code unit, with the kanji ranges
/// grouped at U+3400 in class 4. Grouping keeps the numeral order transitive
/// across scripts and includes unassigned code points in NeeView's ranges.
///
/// 1. whitespace, punctuation, symbols, controls and marks
/// 2. ASCII digits
/// 3. Latin letters (alphabetic scalar values below U+0250)
/// 4. everything else, including other scripts and lone surrogate halves
///
/// This is an approximation. The real function uses the Windows collation
/// tables (for example, it orders ASCII punctuation by its own table, not by
/// code unit), so it **must be verified against a Windows oracle** before it
/// is relied on for parity. See `fixtures/natural-sort/corpus.json` for the
/// cases that depend on it.
pub fn approximate_unit_collation(a: u16, b: u16) -> Ordering {
    unit_sort_key(a).cmp(&unit_sort_key(b))
}

fn unit_sort_key(unit: u16) -> (UnitClass, u16, u16) {
    if is_kanji(unit) {
        (UnitClass::Other, 0x3400, kanji_sort_unit(unit))
    } else {
        (unit_class(unit), unit, 0)
    }
}

/// Splits an archive entry name into path tokens, as `LoosePath.Split` does.
///
/// Splits on `/` and `\`, drops empty parts, and returns nothing for an empty
/// name. Upstream's UNC rule is kept: when the name starts with two
/// backslashes or two slashes, the first token gets `\\` prepended, so
/// `//srv/share/a.jpg` yields `\\srv`, `share`, `a.jpg`. A name that only
/// consists of separators has no tokens, and a mixed start such as `\/srv`
/// is not UNC.
pub fn split_entry_path(name: &str) -> Vec<Cow<'_, str>> {
    let mut tokens: Vec<Cow<'_, str>> = name
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .map(Cow::Borrowed)
        .collect();
    if (name.starts_with("\\\\") || name.starts_with("//"))
        && let Some(first) = tokens.first_mut()
    {
        *first = Cow::Owned(format!("\\\\{first}"));
    }
    tokens
}

/// Orders two entry names as upstream's `OrderByFileName` orders pages.
///
/// Upstream sorts by `PageComparer.DirectoryName`, then `PageComparer.FileName`,
/// both over [`split_entry_path`] tokens. The first pair of tokens that differ
/// is decided by [`compare_natural`]; when one token list is a prefix of the
/// other, the shorter sorts first. The directory comparison drops each name's
/// last token, so:
///
/// * a file in the root sorts before every file in a subdirectory;
/// * `a/z.jpg` sorts before `a/b/1.jpg`, because the directory `a` is a prefix
///   of `a/b`, whatever the file names are.
///
/// `Equal` is possible for different strings (`a/b` and `a\b`, or `a//b`).
/// Upstream relies on LINQ's stable sort for these, so the caller must break
/// the tie with the entry ordinal.
pub fn compare_entry_paths(a: &str, b: &str) -> Ordering {
    compare_entry_paths_with(a, b, approximate_unit_collation)
}

/// [`compare_entry_paths`] with an explicit single-unit collation, as in
/// [`compare_natural_with`].
pub fn compare_entry_paths_with(
    a: &str,
    b: &str,
    single: impl Fn(u16, u16) -> Ordering,
) -> Ordering {
    let tokens_a = split_entry_path(a);
    let tokens_b = split_entry_path(b);
    compare_token_lists(
        directory_tokens(&tokens_a),
        directory_tokens(&tokens_b),
        &single,
    )
    .then_with(|| compare_token_lists(&tokens_a, &tokens_b, &single))
}

fn directory_tokens<'a, 'b>(tokens: &'a [Cow<'b, str>]) -> &'a [Cow<'b, str>] {
    tokens
        .split_last()
        .map_or(tokens, |(_, directory)| directory)
}

fn compare_token_lists(
    xs: &[Cow<'_, str>],
    ys: &[Cow<'_, str>],
    single: &impl Fn(u16, u16) -> Ordering,
) -> Ordering {
    for (x, y) in xs.iter().zip(ys) {
        if x != y {
            return compare_natural_with(x, y, single);
        }
    }
    xs.len().cmp(&ys.len())
}

#[derive(Clone, Copy)]
enum Token<'a> {
    /// Any unit that does not start a number.
    Unit(u16),
    /// `digits ( '.' digits )*`, as folded units.
    Number(&'a [u16]),
}

impl Token<'_> {
    fn first_unit(self) -> u16 {
        match self {
            Token::Unit(unit) => unit,
            Token::Number(number) => number[0],
        }
    }
}

/// Upstream's `StringTokenParser` over already folded units.
///
/// Its three-state machine accepts a `.` into a number only when a digit
/// follows. Otherwise the number ends before the `.`, which is then an
/// ordinary token, so the machine reduces to this longest-match rule.
struct Tokens<'a> {
    rest: &'a [u16],
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        let (&first, tail) = self.rest.split_first()?;
        if !is_digit(first) {
            self.rest = tail;
            return Some(Token::Unit(first));
        }
        let (number, rest) = self.rest.split_at(number_len(self.rest));
        self.rest = rest;
        Some(Token::Number(number))
    }
}

/// Length of the numeric token at the start of `units`, which starts with a digit.
fn number_len(units: &[u16]) -> usize {
    let mut end = digit_run_len(units);
    while units.get(end) == Some(&DOT) && units.get(end + 1).copied().is_some_and(is_digit) {
        end += 1 + digit_run_len(&units[end + 1..]);
    }
    end
}

fn digit_run_len(units: &[u16]) -> usize {
    units.iter().take_while(|&&unit| is_digit(unit)).count()
}

/// Upstream's token loop. `None` means both streams ended together with every
/// token equal, which leaves the decision to the tie-break.
fn compare_tokens(
    a: &[u16],
    b: &[u16],
    single: &impl Fn(u16, u16) -> Ordering,
) -> Option<Ordering> {
    let mut xs = Tokens { rest: a };
    let mut ys = Tokens { rest: b };
    loop {
        let (x, y) = match (xs.next(), ys.next()) {
            (Some(x), Some(y)) => (x, y),
            (Some(_), None) => return Some(Ordering::Greater),
            (None, Some(_)) => return Some(Ordering::Less),
            (None, None) => return None,
        };
        if let (Token::Number(nx), Token::Number(ny)) = (x, y) {
            let order = compare_numbers(nx, ny);
            if order != Ordering::Equal {
                return Some(order);
            }
            continue;
        }
        let (cx, cy) = (x.first_unit(), y.first_unit());
        if cx == cy {
            continue;
        }
        if is_kanji(cx) && is_kanji(cy) {
            return Some(kanji_sort_unit(cx).cmp(&kanji_sort_unit(cy)));
        }
        return Some(single(cx, cy));
    }
}

/// Upstream's `StringToken.CompareTo` for two numeric tokens.
fn compare_numbers(x: &[u16], y: &[u16]) -> Ordering {
    let mut xs = x.split(|&unit| unit == DOT);
    let mut ys = y.split(|&unit| unit == DOT);
    loop {
        match (xs.next(), ys.next()) {
            (Some(rx), Some(ry)) => {
                let order = compare_digit_runs(rx, ry);
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return x.cmp(y),
        }
    }
}

/// Compares two ASCII digit runs by value without converting them.
fn compare_digit_runs(x: &[u16], y: &[u16]) -> Ordering {
    let (x, y) = (strip_leading_zeros(x), strip_leading_zeros(y));
    x.len().cmp(&y.len()).then_with(|| x.cmp(y))
}

fn strip_leading_zeros(run: &[u16]) -> &[u16] {
    let zeros = run.iter().take_while(|&&unit| unit == ZERO).count();
    &run[zeros..]
}

/// The unit that stands for a kanji in the numeral comparison.
///
/// Numerals map to consecutive hiragana from `あ` in table order. Any other
/// kanji keeps its own unit, so it sorts after every numeral.
fn kanji_sort_unit(unit: u16) -> u16 {
    (HIRAGANA_A..)
        .zip(KANJI_ORDER)
        .find_map(|(mapped, numeral)| (numeral == unit).then_some(mapped))
        .unwrap_or(unit)
}

/// Upstream's `StringNormalizeParser`: folds each unit, then composes a
/// dakuten or handakuten mark into the unit before it.
///
/// Upstream keeps the pending unit in a `char` where zero means "nothing
/// pending", so a NUL unit is dropped from the output. That is kept.
fn normalize(source: &str) -> Vec<u16> {
    let mut normalized = Vec::with_capacity(source.len());
    let mut pending = 0_u16;
    for unit in source.encode_utf16() {
        let next = normalize_unit(unit);
        if pending == 0 {
            pending = next;
            continue;
        }
        let composed = if is_dakuten(next) {
            to_dakuten(pending)
        } else if is_handakuten(next) {
            to_handakuten(pending)
        } else {
            pending
        };
        if composed != pending {
            pending = composed;
            continue;
        }
        normalized.push(pending);
        pending = next;
    }
    if pending != 0 {
        normalized.push(pending);
    }
    normalized
}

fn normalize_unit(unit: u16) -> u16 {
    upper_case::to_upper_fast(to_hankaku(to_katakana(to_zenkaku_kana(unit))))
}

fn is_digit(unit: u16) -> bool {
    matches!(unit, 0x0030..=0x0039)
}

fn is_kanji(unit: u16) -> bool {
    matches!(unit, 0x4E00..=0x9FCF | 0xF900..=0xFAFF | 0x3400..=0x4DBF)
}

fn is_dakuten(unit: u16) -> bool {
    matches!(unit, 0x309B | 0x3099)
}

fn is_handakuten(unit: u16) -> bool {
    matches!(unit, 0x309C | 0x309A)
}

/// Half-width kana and punctuation to their full-width forms.
fn to_zenkaku_kana(unit: u16) -> u16 {
    match unit {
        HALF_WIDTH_KANA_FIRST..=HALF_WIDTH_KANA_LAST => {
            FULL_WIDTH_KANA[usize::from(unit - HALF_WIDTH_KANA_FIRST)]
        }
        _ => unit,
    }
}

/// Hiragana to katakana, including the iteration marks `ゝ` and `ゞ`.
fn to_katakana(unit: u16) -> u16 {
    match unit {
        0x3041..=0x3096 | 0x309D..=0x309E => unit + 0x0060,
        _ => unit,
    }
}

/// Full-width ASCII, the ideographic space, `￥` and curly quotes to ASCII.
fn to_hankaku(unit: u16) -> u16 {
    match unit {
        0xFF01..=0xFF5E => unit - 0xFEE0,
        0x3000 => 0x0020,
        0xFFE5 => 0x005C,
        0x201C | 0x201D => 0x0022,
        0x2018 | 0x2019 => 0x0027,
        _ => unit,
    }
}

/// Adds a dakuten to a katakana unit that takes one, else returns it as is.
fn to_dakuten(unit: u16) -> u16 {
    match unit {
        0x30AB..=0x30C1 if unit % 2 == 1 => unit + 1,
        0x30C4..=0x30C8 if unit.is_multiple_of(2) => unit + 1,
        0x30CF..=0x30DB if unit.is_multiple_of(3) => unit + 1,
        0x30FD => unit + 1,
        0x30A6 => unit + 0x004E,
        0x30EF..=0x30F2 => unit + 8,
        _ => unit,
    }
}

/// Adds a handakuten to the katakana `ハヒフヘホ`, else returns the unit as is.
fn to_handakuten(unit: u16) -> u16 {
    match unit {
        0x30CF..=0x30DB if unit.is_multiple_of(3) => unit + 2,
        _ => unit,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum UnitClass {
    Separator,
    Digit,
    Latin,
    Other,
}

/// Classifies one UTF-16 unit for [`approximate_unit_collation`].
///
/// The alphabetic and alphanumeric tests come from the toolchain's Unicode
/// tables, so for characters Unicode adds or reclassifies this order can move
/// between Rust releases, unlike the frozen upper-case table. That is
/// acceptable only while the order is an approximation awaiting the Windows
/// oracle; the replacement must be frozen.
fn unit_class(unit: u16) -> UnitClass {
    let Some(c) = char::from_u32(u32::from(unit)) else {
        return UnitClass::Other;
    };
    if c.is_ascii_digit() {
        return UnitClass::Digit;
    }
    if !c.is_alphanumeric() {
        return UnitClass::Separator;
    }
    if c.is_alphabetic() && unit < 0x0250 {
        return UnitClass::Latin;
    }
    UnitClass::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted<'a>(names: &[&'a str]) -> Vec<&'a str> {
        let mut names = names.to_vec();
        names.sort_by(|a, b| compare_natural(a, b));
        names
    }

    fn sorted_paths<'a>(names: &[&'a str]) -> Vec<&'a str> {
        let mut names = names.to_vec();
        names.sort_by(|a, b| compare_entry_paths(a, b));
        names
    }

    /// Token-level comparison, before the tie-break.
    fn token_order(a: &str, b: &str) -> Option<Ordering> {
        compare_tokens(&normalize(a), &normalize(b), &approximate_unit_collation)
    }

    fn units(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn unit_of(c: char) -> u16 {
        c.encode_utf16(&mut [0; 2])[0]
    }

    fn tokens_of(s: &str) -> Vec<String> {
        let normalized = normalize(s);
        Tokens { rest: &normalized }
            .map(|token| match token {
                Token::Unit(unit) => String::from_utf16_lossy(&[unit]),
                Token::Number(number) => format!("#{}", String::from_utf16_lossy(number)),
            })
            .collect()
    }

    /// Every ordered string of up to `max_len` fragments, in a fixed order.
    fn generated(fragments: &[&str], max_len: usize) -> Vec<String> {
        let mut all = vec![String::new()];
        let mut frontier = vec![String::new()];
        for _ in 0..max_len {
            frontier = frontier
                .iter()
                .flat_map(|prefix| fragments.iter().map(move |f| format!("{prefix}{f}")))
                .collect();
            all.extend(frontier.iter().cloned());
        }
        all
    }

    /// Antisymmetry and transitivity of `<=` and `<` over every pair and triple.
    fn assert_weak_order(names: &[String], compare: impl Fn(&str, &str) -> Ordering) {
        let matrix: Vec<Vec<Ordering>> = names
            .iter()
            .map(|a| names.iter().map(|b| compare(a, b)).collect())
            .collect();
        for (i, row) in matrix.iter().enumerate() {
            for (j, &ij) in row.iter().enumerate() {
                assert_eq!(
                    ij,
                    matrix[j][i].reverse(),
                    "antisymmetry of {:?} and {:?}",
                    names[i],
                    names[j]
                );
                for (k, &jk) in matrix[j].iter().enumerate() {
                    let ik = matrix[i][k];
                    if ij != Ordering::Greater && jk != Ordering::Greater {
                        assert_ne!(
                            ik,
                            Ordering::Greater,
                            "transitivity of {:?} {:?} {:?}",
                            names[i],
                            names[j],
                            names[k]
                        );
                    }
                    if (ij == Ordering::Less && jk != Ordering::Greater)
                        || (ij != Ordering::Greater && jk == Ordering::Less)
                    {
                        assert_eq!(
                            ik,
                            Ordering::Less,
                            "strict transitivity of {:?} {:?} {:?}",
                            names[i],
                            names[j],
                            names[k]
                        );
                    }
                }
            }
        }
    }

    // Upstream's own cases (NeeView.UnitTest/NatualComparer.cs).

    #[test]
    fn single_digit_names_sort_numerically() {
        let names = ["9", "8", "7", "6", "5", "4", "3", "2", "1", "0"];
        assert_eq!(
            sorted(&names),
            ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"]
        );
    }

    #[test]
    fn single_kanji_numerals_sort_in_numeral_order() {
        let names = [
            "十", "九", "八", "七", "六", "五", "四", "三", "二", "一", "零",
        ];
        assert_eq!(
            sorted(&names),
            [
                "零", "一", "二", "三", "四", "五", "六", "七", "八", "九", "十"
            ]
        );
    }

    #[test]
    fn non_ascii_digits_compare_as_ordinary_characters() {
        // NKO DIGIT ONE and TWO are Unicode digits but not ASCII digits.
        assert_eq!(compare_natural("\u{07C1}", "\u{07C2}"), Ordering::Less);
        assert_eq!(tokens_of("\u{07C1}\u{07C2}"), ["\u{07C1}", "\u{07C2}"]);
    }

    #[test]
    fn explorer_probe_names_form_a_total_order_with_width_twins_tied_until_the_tie_break() {
        let names: Vec<String> = [
            "!123", "_123", "123", "a", "A", "@", "！123", "＿123", "あ", " ", "　",
        ]
        .map(String::from)
        .to_vec();
        assert_weak_order(&names, compare_natural);
        for (a, b) in [
            ("!123", "！123"),
            ("_123", "＿123"),
            (" ", "　"),
            ("a", "A"),
        ] {
            assert_eq!(token_order(a, b), None, "{a:?} and {b:?} tie on tokens");
            assert_ne!(compare_natural(a, b), Ordering::Equal);
        }
        assert_eq!(compare_natural("!123", "！123"), Ordering::Less);
    }

    // Numbers.

    #[test]
    fn zero_padded_numbers_sort_with_more_zeros_first() {
        assert_eq!(sorted(&["a1", "a01", "a001"]), ["a001", "a01", "a1"]);
        assert_eq!(
            sorted(&["a1", "a2", "a01", "a10"]),
            ["a01", "a1", "a2", "a10"]
        );
    }

    #[test]
    fn equal_values_with_different_padding_never_compare_equal() {
        assert_eq!(token_order("a01", "a1"), Some(Ordering::Less));
        assert_eq!(token_order("0", "00"), Some(Ordering::Less));
        assert_eq!(token_order("00", "000"), Some(Ordering::Less));
    }

    #[test]
    fn dotted_numbers_compare_component_by_component() {
        assert_eq!(sorted(&["1.10", "1.5a", "1.5"]), ["1.5", "1.5a", "1.10"]);
        assert_eq!(
            sorted(&["v1.10.1", "v1.9.9", "v1.9"]),
            ["v1.9", "v1.9.9", "v1.10.1"]
        );
        assert_eq!(token_order("1.05", "1.5"), Some(Ordering::Less));
    }

    #[test]
    fn a_dot_joins_a_number_only_when_a_digit_follows() {
        assert_eq!(tokens_of("1.5"), ["#1.5"]);
        assert_eq!(tokens_of("1.5.25"), ["#1.5.25"]);
        assert_eq!(tokens_of("1.a"), ["#1", ".", "A"]);
        assert_eq!(tokens_of("1."), ["#1", "."]);
        assert_eq!(tokens_of("1..5"), ["#1", ".", ".", "#5"]);
        assert_eq!(tokens_of("a.5"), ["A", ".", "#5"]);
        assert_eq!(tokens_of("12ab3"), ["#12", "A", "B", "#3"]);
    }

    #[test]
    fn a_number_with_fewer_components_sorts_before_one_with_more() {
        assert_eq!(compare_natural("1", "1.5"), Ordering::Less);
        assert_eq!(compare_natural("1.a", "1.5"), Ordering::Less);
        assert_eq!(compare_natural("1", "1."), Ordering::Less);
        assert_eq!(compare_natural("1..5", "1.5"), Ordering::Less);
    }

    #[test]
    fn a_digit_run_sorts_against_a_letter_through_the_single_unit_hook() {
        assert_eq!(
            compare_natural_with("a1", "ab", |_, _| Ordering::Less),
            Ordering::Less
        );
        assert_eq!(
            compare_natural_with("a1", "ab", |_, _| Ordering::Greater),
            Ordering::Greater
        );
    }

    #[test]
    fn huge_digit_runs_compare_by_value_without_wrapping() {
        let nine_digits_30 = "9".repeat(30);
        let one_and_zeros_30 = format!("1{}", "0".repeat(30));
        // 10^30 > 10^30 - 1, although both wrap in an i64 accumulator.
        assert_eq!(
            compare_natural(&nine_digits_30, &one_and_zeros_30),
            Ordering::Less
        );
        assert_eq!(
            compare_natural(
                &format!("p{one_and_zeros_30}.jpg"),
                &format!("p{nine_digits_30}.jpg")
            ),
            Ordering::Greater
        );
        // 2^64 is 20 digits and exceeds i64::MAX (19 digits).
        assert_eq!(
            compare_natural("18446744073709551616", "9223372036854775808"),
            Ordering::Greater
        );
        let lower = format!("{}7", "1".repeat(40));
        let higher = format!("{}8", "1".repeat(40));
        assert_eq!(compare_natural(&lower, &higher), Ordering::Less);
    }

    #[test]
    fn numbers_beyond_i64_compare_by_value_where_upstream_wraps() {
        // Upstream's long accumulator wraps: 2^63 becomes negative and 10^19 too,
        // so NaturalComparer reports both as lower than a single digit.
        assert_eq!(
            compare_natural("9223372036854775808", "1"),
            Ordering::Greater
        );
        assert_eq!(
            compare_natural("10000000000000000000", "5"),
            Ordering::Greater
        );
        assert_eq!(
            compare_natural("9223372036854775807", "5"),
            Ordering::Greater
        );
    }

    #[test]
    fn huge_digit_runs_ignore_leading_zeros_for_value_and_use_them_for_the_tie() {
        let padded = format!("{}5", "0".repeat(35));
        assert_eq!(token_order(&padded, "6"), Some(Ordering::Less));
        assert_eq!(token_order(&padded, "5"), Some(Ordering::Less));
        assert_eq!(token_order("5", &padded), Some(Ordering::Greater));
        assert_eq!(
            token_order(&padded, &format!("{}5", "0".repeat(36))),
            Some(Ordering::Greater)
        );
    }

    // Folding.

    #[test]
    fn full_width_digits_and_letters_fold_to_ascii_and_ignore_case() {
        assert_eq!(token_order("ＡＢＣ１２", "abc12"), None);
        assert_eq!(token_order("ｆｉｌｅ０１０.ｊｐｇ", "FILE010.JPG"), None);
        assert_eq!(tokens_of("１２．５"), ["#12.5"]);
        assert_eq!(sorted(&["ｆ１０", "ｆ２", "f1"]), ["f1", "ｆ２", "ｆ１０"]);
    }

    #[test]
    fn full_width_punctuation_spaces_and_curly_quotes_fold_to_ascii() {
        assert_eq!(normalize("！～　￥“”‘’"), units("!~ \\\"\"''"));
        assert_eq!(normalize("＿"), units("_"));
    }

    #[test]
    fn non_ascii_letters_upper_case_through_the_frozen_table() {
        assert_eq!(normalize("éЖω"), units("ÉЖΩ"));
        assert_eq!(token_order("straße", "STRAßE"), None);
    }

    #[test]
    fn half_width_kana_fold_to_full_width_kana() {
        assert_eq!(token_order("ｱｲｳｴｵ", "アイウエオ"), None);
        assert_eq!(normalize("｡｢｣､･ｰ"), units("。「」、・ー"));
        assert_eq!(token_order("ｶﾅ", "カナ"), None);
    }

    #[test]
    fn half_width_kana_table_matches_its_glyph_listing() {
        let glyphs = "。「」、・ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン゛゜";
        assert_eq!(FULL_WIDTH_KANA.to_vec(), units(glyphs));
        assert_eq!(
            FULL_WIDTH_KANA.len(),
            usize::from(HALF_WIDTH_KANA_LAST - HALF_WIDTH_KANA_FIRST) + 1
        );
    }

    #[test]
    fn hiragana_and_katakana_tie_on_tokens_and_the_tie_break_uses_code_unit_order() {
        assert_eq!(token_order("あいうえお", "アイウエオ"), None);
        assert_eq!(token_order("ぁゝゞ", "ァヽヾ"), None);
        assert_eq!(compare_natural("あ", "ア"), Ordering::Less);
        assert_eq!(compare_natural("ア", "あ"), Ordering::Greater);
    }

    #[test]
    fn dakuten_and_handakuten_marks_compose_with_the_preceding_kana() {
        for composed in [
            "ガ",
            "が",
            "か\u{309B}",
            "か\u{3099}",
            "カ\u{309B}",
            "カ\u{3099}",
            "ｶ\u{FF9E}",
            "か\u{FF9E}",
        ] {
            assert_eq!(token_order(composed, "ガ"), None, "{composed:?}");
        }
        for composed in ["パ", "ぱ", "は\u{309C}", "ハ\u{309A}", "ﾊ\u{FF9F}"] {
            assert_eq!(token_order(composed, "パ"), None, "{composed:?}");
        }
        assert_eq!(normalize("ウ\u{309B}"), units("ヴ"));
        assert_eq!(
            normalize("ワ\u{309B}ヰ\u{309B}ヱ\u{309B}ヲ\u{309B}"),
            units("ヷヸヹヺ")
        );
        assert_eq!(normalize("ヽ\u{309B}"), units("ヾ"));
        assert_eq!(normalize("ツ\u{309B}ト\u{309B}"), units("ヅド"));
        assert_eq!(
            normalize("ハ\u{309B}ヒ\u{309B}フ\u{309B}ヘ\u{309B}ホ\u{309B}"),
            units("バビブベボ")
        );
        assert_eq!(
            normalize("ハ\u{309C}ヒ\u{309C}フ\u{309C}ヘ\u{309C}ホ\u{309C}"),
            units("パピプペポ")
        );
    }

    #[test]
    fn a_mark_that_cannot_compose_stays_a_separate_unit() {
        assert_eq!(normalize("ア\u{309B}"), [0x30A2, 0x309B]);
        assert_eq!(normalize("ガ\u{309B}"), [0x30AC, 0x309B]);
        assert_eq!(normalize("パ\u{309C}"), [0x30D1, 0x309C]);
        assert_eq!(normalize("\u{309B}"), [0x309B]);
        assert_eq!(normalize("a\u{309B}"), [0x0041, 0x309B]);
        assert_ne!(token_order("ア\u{309B}", "ア"), None);
    }

    #[test]
    fn a_nul_unit_is_dropped_and_blocks_composition() {
        assert_eq!(normalize("a\0b"), units("AB"));
        assert_eq!(normalize("\0\0"), Vec::<u16>::new());
        assert_eq!(normalize("カ\0\u{309B}"), [0x30AB, 0x309B]);
        assert_eq!(token_order("a\0", "a"), None);
        assert_eq!(compare_natural("a\0", "a"), Ordering::Greater);
    }

    // Kanji.

    #[test]
    fn kanji_numerals_follow_the_numeral_table_not_code_point_order() {
        let numerals: Vec<String> = "零一壱二弐三参四肆五伍六陸七漆八捌九玖十拾什上前中下後"
            .chars()
            .map(String::from)
            .collect();
        for pair in numerals.windows(2) {
            assert_eq!(
                compare_natural(&pair[0], &pair[1]),
                Ordering::Less,
                "{} before {}",
                pair[0],
                pair[1]
            );
        }
        // By code point 三 (U+4E09) precedes 二 (U+4E8C) and 九 (U+4E5D) precedes 八 (U+516B).
        assert!('三' < '二' && '九' < '八');
        assert_eq!(compare_natural("二", "三"), Ordering::Less);
        assert_eq!(compare_natural("八", "九"), Ordering::Less);
    }

    #[test]
    fn kanji_outside_the_numeral_table_sort_after_numerals_in_code_unit_order() {
        assert_eq!(compare_natural("後", "漢"), Ordering::Less);
        assert_eq!(compare_natural("一", "字"), Ordering::Less);
        assert_eq!(compare_natural("字", "漢"), Ordering::Less);
        assert_eq!(compare_natural("漢", "字"), Ordering::Greater);
    }

    #[test]
    fn kanji_comparison_stops_at_the_first_differing_token() {
        assert_eq!(compare_natural("一z", "二a"), Ordering::Less);
        assert_eq!(compare_natural("第2話", "第10話"), Ordering::Less);
    }

    #[test]
    fn the_ideographic_zero_is_not_a_kanji_and_uses_the_single_unit_hook() {
        assert!(!is_kanji(0x3007));
        assert_eq!(
            compare_natural_with("〇", "一", |_, _| Ordering::Greater),
            Ordering::Greater
        );
        assert_eq!(compare_natural("〇", "一"), Ordering::Less);
    }

    #[test]
    fn kanji_ranges_match_upstream() {
        for unit in [0x4E00, 0x9FCF, 0xF900, 0xFAFF, 0x3400, 0x4DBF] {
            assert!(is_kanji(unit), "{unit:04X}");
        }
        for unit in [0x4DFF, 0x9FD0, 0xF8FF, 0xFB00, 0x33FF, 0x3042] {
            assert!(!is_kanji(unit), "{unit:04X}");
        }
    }

    // Hook, tie-break, edge cases.

    #[test]
    fn the_single_unit_hook_decides_mismatches_between_different_units() {
        let reversed = |a: u16, b: u16| b.cmp(&a);
        assert_eq!(compare_natural_with("a", "b", reversed), Ordering::Greater);
        assert_eq!(
            compare_natural_with("xa", "xb", reversed),
            Ordering::Greater
        );
        assert_eq!(compare_natural("a", "b"), Ordering::Less);
    }

    #[test]
    fn a_hook_that_reports_equal_ends_the_comparison_as_equal() {
        // Upstream returns StrCmpLogical's 0 immediately, skipping the tie-break.
        assert_eq!(
            compare_natural_with("a1", "b2", |_, _| Ordering::Equal),
            Ordering::Equal
        );
    }

    #[test]
    fn the_hook_is_not_consulted_for_equal_units_or_numbers() {
        let forbidden = |_: u16, _: u16| -> Ordering { panic!("hook called") };
        assert_eq!(
            compare_natural_with("a1b", "A1b", forbidden),
            Ordering::Greater
        );
        assert_eq!(compare_natural_with("p2", "p10", forbidden), Ordering::Less);
        assert_eq!(compare_natural_with("p2", "p2x", forbidden), Ordering::Less);
    }

    #[test]
    fn empty_names_sort_first_and_equal_names_are_equal() {
        assert_eq!(compare_natural("", ""), Ordering::Equal);
        assert_eq!(compare_natural("", "a"), Ordering::Less);
        assert_eq!(compare_natural("a", ""), Ordering::Greater);
        assert_eq!(compare_natural("", "0"), Ordering::Less);
        assert_eq!(compare_natural("img01.jpg", "img01.jpg"), Ordering::Equal);
    }

    #[test]
    fn a_name_with_leftover_tokens_sorts_after_its_prefix() {
        assert_eq!(compare_natural("img", "img1"), Ordering::Less);
        assert_eq!(compare_natural("img1", "img1a"), Ordering::Less);
        assert_eq!(compare_natural("img1.jpg", "img1.jpg.bak"), Ordering::Less);
    }

    #[test]
    fn astral_characters_compare_by_utf16_unit_not_by_code_point() {
        // U+10400 is D801 DC00 in UTF-16, below U+FB01, but above it as a code point.
        assert!('\u{FB01}' < '\u{10400}');
        assert_eq!(compare_natural("\u{10400}", "\u{FB01}"), Ordering::Less);
    }

    #[test]
    fn astral_characters_keep_their_case_because_surrogates_are_not_folded() {
        assert_eq!(token_order("\u{10400}", "\u{10428}"), Some(Ordering::Less));
        assert_eq!(normalize("\u{10428}"), units("\u{10428}"));
    }

    #[test]
    fn kanji_order_is_transitive_across_unicode_classes() {
        // FA6E is unassigned but lies within NeeView's compatibility kanji range.
        assert_weak_order(
            &["A".into(), "漢".into(), "\u{FA6E}".into()],
            compare_natural,
        );
    }

    #[test]
    fn approximate_collation_orders_by_class_then_code_unit() {
        let ascending = [
            ' ', '!', '_', '0', '9', 'A', 'Z', 'É', 'Ж', '\u{07C1}', 'あ', '漢',
        ];
        for pair in ascending.windows(2) {
            let (a, b) = (unit_of(pair[0]), unit_of(pair[1]));
            assert_eq!(
                approximate_unit_collation(a, b),
                Ordering::Less,
                "{:?} before {:?}",
                pair[0],
                pair[1]
            );
            assert_eq!(approximate_unit_collation(b, a), Ordering::Greater);
        }
        assert_eq!(approximate_unit_collation(0x41, 0x41), Ordering::Equal);
    }

    #[test]
    fn approximate_collation_puts_lone_surrogate_halves_with_other_scripts() {
        assert_eq!(
            approximate_unit_collation(0xD83D, u16::from(b'Z')),
            Ordering::Greater
        );
        assert_eq!(
            approximate_unit_collation(0xD83D, 0x3042),
            Ordering::Greater
        );
        assert_eq!(
            approximate_unit_collation(0xDE00, 0xD83D),
            Ordering::Greater
        );
    }

    #[test]
    fn natural_order_is_a_strict_total_order_over_generated_names() {
        let fragments = [
            "a", "B", "1", "01", "10", "1.5", ".", "ａ", "１", "あ", "ア", "ｱ", "一", "十",
        ];
        let names = generated(&fragments, 2);
        assert_eq!(names.len(), 1 + 14 + 14 * 14);
        assert_weak_order(&names, compare_natural);
        for a in &names {
            for b in &names {
                assert_eq!(
                    compare_natural(a, b) == Ordering::Equal,
                    a == b,
                    "{a:?} {b:?}"
                );
            }
        }
    }

    #[test]
    fn natural_order_stays_transitive_over_digit_dot_and_letter_runs() {
        let fragments = ["1", "0", ".", "a", "一"];
        let names = generated(&fragments, 3);
        assert_eq!(names.len(), 1 + 5 + 25 + 125);
        assert_weak_order(&names, compare_natural);
    }

    #[test]
    fn natural_order_sorts_generated_names_without_panicking() {
        let fragments = ["a", "1", "01", ".", "ａ", "あ", "一", "\u{10400}", " "];
        let mut names = generated(&fragments, 3);
        names.sort_by(|a, b| compare_natural(a, b));
        assert!(
            names
                .windows(2)
                .all(|w| compare_natural(&w[0], &w[1]) != Ordering::Greater)
        );
    }

    // Entry paths.

    fn split(name: &str) -> Vec<String> {
        split_entry_path(name)
            .into_iter()
            .map(Cow::into_owned)
            .collect()
    }

    #[test]
    fn splitting_drops_empty_parts_and_accepts_both_separators() {
        assert_eq!(split(""), Vec::<String>::new());
        assert_eq!(split("a"), ["a"]);
        assert_eq!(split("a/b\\c"), ["a", "b", "c"]);
        assert_eq!(split("a//b\\\\c/"), ["a", "b", "c"]);
        assert_eq!(split("/a"), ["a"]);
        assert_eq!(split("/"), Vec::<String>::new());
        assert_eq!(split("\\/\\"), Vec::<String>::new());
    }

    #[test]
    fn splitting_prefixes_two_backslashes_to_the_first_token_of_a_unc_name() {
        assert_eq!(
            split("\\\\srv\\share\\a.jpg"),
            ["\\\\srv", "share", "a.jpg"]
        );
        assert_eq!(split("//srv/share/a.jpg"), ["\\\\srv", "share", "a.jpg"]);
        assert_eq!(split("\\\\\\srv"), ["\\\\srv"]);
        assert_eq!(split("///srv/x"), ["\\\\srv", "x"]);
    }

    #[test]
    fn splitting_does_not_treat_a_mixed_or_single_leading_separator_as_unc() {
        assert_eq!(split("\\/srv/x"), ["srv", "x"]);
        assert_eq!(split("/\\srv"), ["srv"]);
        assert_eq!(split("\\srv"), ["srv"]);
        assert_eq!(split("\\\\"), Vec::<String>::new());
        assert_eq!(split("//"), Vec::<String>::new());
    }

    #[test]
    fn splitting_borrows_every_token_except_a_rebuilt_unc_head() {
        let plain = split_entry_path("a/b");
        assert!(plain.iter().all(|token| matches!(token, Cow::Borrowed(_))));
        let unc = split_entry_path("//srv/b");
        assert!(matches!(unc[0], Cow::Owned(_)));
        assert!(matches!(unc[1], Cow::Borrowed(_)));
    }

    #[test]
    fn files_in_one_directory_sort_naturally() {
        assert_eq!(
            sorted_paths(&["dir/10.jpg", "dir/2.jpg", "dir/1.jpg"]),
            ["dir/1.jpg", "dir/2.jpg", "dir/10.jpg"]
        );
    }

    #[test]
    fn a_directory_sorts_before_a_longer_directory_name_with_the_same_start() {
        assert_eq!(
            sorted_paths(&["dir2/1.jpg", "dir/10.jpg", "dir/2.jpg"]),
            ["dir/2.jpg", "dir/10.jpg", "dir2/1.jpg"]
        );
    }

    #[test]
    fn directory_numbers_compare_by_value() {
        assert_eq!(
            sorted_paths(&["ch10/1.jpg", "ch2/9.jpg", "ch1/5.jpg"]),
            ["ch1/5.jpg", "ch2/9.jpg", "ch10/1.jpg"]
        );
    }

    #[test]
    fn files_in_a_directory_sort_before_files_in_its_subdirectories_whatever_their_names() {
        assert_eq!(
            sorted_paths(&["a/b/1.jpg", "a/z.jpg", "a/1.jpg"]),
            ["a/1.jpg", "a/z.jpg", "a/b/1.jpg"]
        );
    }

    #[test]
    fn root_files_sort_before_files_in_any_directory() {
        assert_eq!(
            sorted_paths(&["a/1.jpg", "z.jpg", "b/b/1.jpg", "10.jpg"]),
            ["10.jpg", "z.jpg", "a/1.jpg", "b/b/1.jpg"]
        );
    }

    #[test]
    fn sibling_directories_compare_before_file_names() {
        assert_eq!(
            sorted_paths(&["a/c/1.jpg", "a/b/9.jpg", "a/b/10.jpg"]),
            ["a/b/9.jpg", "a/b/10.jpg", "a/c/1.jpg"]
        );
    }

    #[test]
    fn separators_mix_freely_and_empty_parts_do_not_matter() {
        assert_eq!(
            compare_entry_paths("a\\b/1.jpg", "a/b\\1.jpg"),
            Ordering::Equal
        );
        assert_eq!(compare_entry_paths("a//b.jpg", "a/b.jpg"), Ordering::Equal);
        assert_eq!(compare_entry_paths("/a/b.jpg", "a/b.jpg"), Ordering::Equal);
        assert_eq!(compare_entry_paths("a\\2.jpg", "a/10.jpg"), Ordering::Less);
        assert_eq!(
            compare_entry_paths("a/10.jpg", "a\\2.jpg"),
            Ordering::Greater
        );
    }

    #[test]
    fn identical_and_empty_entry_names_compare_equal() {
        assert_eq!(compare_entry_paths("", ""), Ordering::Equal);
        assert_eq!(compare_entry_paths("", "///"), Ordering::Equal);
        assert_eq!(compare_entry_paths("a/b", "a/b"), Ordering::Equal);
        assert_eq!(compare_entry_paths("", "a"), Ordering::Less);
    }

    #[test]
    fn a_unc_head_differs_from_the_same_name_without_the_prefix() {
        assert_eq!(
            compare_entry_paths("//srv/x.jpg", "\\\\srv\\x.jpg"),
            Ordering::Equal
        );
        assert_ne!(
            compare_entry_paths("//srv/x.jpg", "srv/x.jpg"),
            Ordering::Equal
        );
        // The backslash heading the UNC token sorts as a separator, before letters.
        assert_eq!(
            compare_entry_paths("\\\\srv/x.jpg", "a/x.jpg"),
            Ordering::Less
        );
    }

    #[test]
    fn entry_names_that_differ_only_in_width_or_case_tie_per_token_then_use_the_tie_break() {
        assert_eq!(
            compare_entry_paths("DIR/a.jpg", "dir/a.jpg"),
            Ordering::Less
        );
        assert_eq!(
            compare_entry_paths("ｄｉｒ/1.jpg", "dir/1.jpg"),
            Ordering::Greater
        );
    }

    #[test]
    fn entry_path_comparison_passes_the_hook_down_to_every_token_comparison() {
        let reversed = |a: u16, b: u16| b.cmp(&a);
        assert_eq!(
            compare_entry_paths_with("a/x.jpg", "b/x.jpg", reversed),
            Ordering::Greater
        );
        assert_eq!(
            compare_entry_paths_with("a/x.jpg", "a/y.jpg", reversed),
            Ordering::Greater
        );
        assert_eq!(compare_entry_paths("a/x.jpg", "b/x.jpg"), Ordering::Less);
    }

    #[test]
    fn entry_path_order_is_a_weak_order_over_generated_names() {
        let fragments = ["a", "a/", "b/", "1", "10", "/", "\\", "//", ".jpg", "あ"];
        assert_weak_order(&generated(&fragments, 2), compare_entry_paths);
        let nested = ["a/", "b\\", "1", "10", "x"];
        assert_weak_order(&generated(&nested, 3), compare_entry_paths);
        let mut names = generated(&fragments, 3);
        names.sort_by(|a, b| compare_entry_paths(a, b));
        assert!(
            names
                .windows(2)
                .all(|w| compare_entry_paths(&w[0], &w[1]) != Ordering::Greater)
        );
    }
}
