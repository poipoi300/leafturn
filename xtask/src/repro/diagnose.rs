//! What to tell a developer when two builds of one binary differ.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

/// Shortest printable run `strings` would report.
const MIN_RUN: usize = 8;
/// Lines of each kind a report shows.
const SHOWN: usize = 12;
/// Differing bytes closer together than this belong to one region.
const MERGE_GAP: usize = 16;
/// Shortest host path worth searching for; shorter ones match too much.
const MIN_PATH: usize = 6;

/// A binary's lower-case hexadecimal SHA-256.
pub fn sha256(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Where two byte strings first differ, and how many of their common bytes differ.
pub fn first_difference(a: &[u8], b: &[u8]) -> Option<(usize, usize)> {
    let first = a.iter().zip(b).position(|(x, y)| x != y);
    let differing = a.iter().zip(b).filter(|(x, y)| x != y).count();
    match first {
        Some(offset) => Some((offset, differing)),
        None if a.len() != b.len() => Some((a.len().min(b.len()), 0)),
        None => None,
    }
}

/// Where two byte strings differ, as `(start, end)` ranges. Differences less than
/// [`MERGE_GAP`] bytes apart are one range, so a changed constant is one line.
pub fn differing_regions(a: &[u8], b: &[u8]) -> Vec<(usize, usize)> {
    let mut regions: Vec<(usize, usize)> = Vec::new();
    for (offset, _) in a.iter().zip(b).enumerate().filter(|(_, (x, y))| x != y) {
        match regions.last_mut() {
            Some((_, end)) if offset < *end + MERGE_GAP => *end = offset + 1,
            _ => regions.push((offset, offset + 1)),
        }
    }
    regions
}

/// The printable ASCII runs of at least [`MIN_RUN`] bytes, as `strings -a` lists them.
pub fn printable_runs(bytes: &[u8]) -> Vec<&str> {
    let mut runs = Vec::new();
    let mut start = None;
    for (index, byte) in bytes.iter().enumerate() {
        let printable = byte.is_ascii_graphic() || *byte == b' ';
        match (printable, start) {
            (true, None) => start = Some(index),
            (false, Some(from)) => {
                if index - from >= MIN_RUN {
                    runs.push(from..index);
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start
        && bytes.len() - from >= MIN_RUN
    {
        runs.push(from..bytes.len());
    }
    runs.into_iter()
        .filter_map(|range| std::str::from_utf8(&bytes[range]).ok())
        .collect()
}

/// Strings found only in `a` and only in `b`, counted as a multiset.
pub fn string_differences<'a>(a: &[&'a str], b: &[&'a str]) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut balance: BTreeMap<&str, i64> = BTreeMap::new();
    for run in a {
        *balance.entry(run).or_default() += 1;
    }
    for run in b {
        *balance.entry(run).or_default() -= 1;
    }
    let mut only_a = Vec::new();
    let mut only_b = Vec::new();
    for (run, count) in balance {
        for _ in 0..count.max(0) {
            only_a.push(run);
        }
        for _ in 0..(-count).max(0) {
            only_b.push(run);
        }
    }
    (only_a, only_b)
}

/// How often `needle` occurs in `haystack`.
pub fn occurrences(haystack: &[u8], needle: &str) -> usize {
    let needle = needle.as_bytes();
    if needle.len() < MIN_PATH {
        return 0;
    }
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

/// One binary built twice.
pub struct Pair<'a> {
    /// The binary's file name.
    pub name: &'a str,
    /// Bytes from the first checkout.
    pub a: &'a [u8],
    /// Bytes from the second checkout.
    pub b: &'a [u8],
}

/// A readable account of how `pair` differs: sizes, the first differing byte
/// and the strings only one build holds, which names the leaking path or hash.
pub fn explain(pair: &Pair<'_>) -> String {
    let mut text = format!(
        "{}: {} bytes ({}) against {} bytes ({})\n",
        pair.name,
        pair.a.len(),
        &sha256(pair.a)[..16],
        pair.b.len(),
        &sha256(pair.b)[..16],
    );
    match first_difference(pair.a, pair.b) {
        Some((offset, differing)) => {
            let _ = writeln!(
                text,
                "  first difference at byte {offset:#x}; {differing} of the common bytes differ"
            );
        }
        None => text.push_str("  the bytes are identical\n"),
    }
    let regions = differing_regions(pair.a, pair.b);
    if !regions.is_empty() {
        let _ = writeln!(
            text,
            "  {} differing region(s); map an offset to a section with `readelf -S` and to a symbol with `nm -n`:",
            regions.len()
        );
        for (start, end) in regions.iter().take(SHOWN) {
            let _ = writeln!(text, "    {start:#x}..{end:#x} ({} bytes)", end - start);
        }
    }
    let (only_a, only_b) = string_differences(&printable_runs(pair.a), &printable_runs(pair.b));
    for (label, only) in [("first", &only_a), ("second", &only_b)] {
        let _ = writeln!(text, "  {} string(s) only in the {label} build", only.len());
        for run in only.iter().take(SHOWN) {
            let _ = writeln!(text, "    {}", run.chars().take(160).collect::<String>());
        }
    }
    text
}

/// Host paths a binary still carries: each is a build that is not portable
/// even when two local builds happen to agree.
pub fn leaks(name: &str, bytes: &[u8], paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter_map(|path| {
            let count = occurrences(bytes, path);
            (count > 0).then(|| format!("{name} embeds `{path}` {count} time(s)"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_the_published_vector() {
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn first_difference_names_the_offset_and_the_count() {
        assert_eq!(first_difference(b"abcdef", b"abcdef"), None);
        assert_eq!(first_difference(b"abcdef", b"abXdeY"), Some((2, 2)));
        assert_eq!(first_difference(b"abc", b"abcd"), Some((3, 0)));
    }

    #[test]
    fn nearby_differences_merge_into_one_region() {
        assert!(differing_regions(b"abcdef", b"abcdef").is_empty());
        let a = [0_u8; 100];
        let mut b = a;
        for offset in [3, 5, 40, 41, 99] {
            b[offset] = 1;
        }
        assert_eq!(differing_regions(&a, &b), [(3, 6), (40, 42), (99, 100)]);
    }

    #[test]
    fn printable_runs_skip_short_and_binary_stretches() {
        let bytes = b"\0short\0/leafturn/src/main.rs\0\x01abcdefgh";
        assert_eq!(printable_runs(bytes), ["/leafturn/src/main.rs", "abcdefgh"]);
        assert!(printable_runs(b"\xff\xfe").is_empty());
    }

    #[test]
    fn string_differences_count_repeats_on_each_side() {
        let (only_a, only_b) = string_differences(
            &["same", "gone", "twice", "twice"],
            &["same", "twice", "added"],
        );
        assert_eq!(only_a, ["gone", "twice"]);
        assert_eq!(only_b, ["added"]);
    }

    #[test]
    fn occurrences_ignore_needles_too_short_to_mean_anything() {
        assert_eq!(occurrences(b"/w/a /w/a", "/w/a"), 0);
        assert_eq!(occurrences(b"x/work/a/y/work/a/z", "/work/a"), 2);
    }

    #[test]
    fn explain_shows_the_string_that_differs() {
        let a = b"\0padding\0panic at /work/short/src/lib.rs\0";
        let b = b"\0padding\0panic at /work/much-longer/src/lib.rs\0";
        let text = explain(&Pair {
            name: "lt-app",
            a,
            b,
        });
        assert!(text.starts_with("lt-app: 41 bytes ("), "{text}");
        assert!(text.contains("first difference at byte 0x"), "{text}");
        assert!(text.contains("differing region(s)"), "{text}");
        assert!(text.contains("    0x18..0x"), "{text}");
        assert!(
            text.contains("1 string(s) only in the first build"),
            "{text}"
        );
        assert!(
            text.contains("    panic at /work/short/src/lib.rs"),
            "{text}"
        );
        assert!(
            text.contains("    panic at /work/much-longer/src/lib.rs"),
            "{text}"
        );
        let same = explain(&Pair {
            name: "lt-app",
            a,
            b: a,
        });
        assert!(same.contains("the bytes are identical"), "{same}");
    }

    #[test]
    fn leaks_list_each_host_path_a_binary_carries() {
        let paths = vec!["/work/short".to_owned(), "/home/dev/.cargo".to_owned()];
        assert_eq!(
            leaks("lt-app", b"at /work/short/src/lib.rs", &paths),
            ["lt-app embeds `/work/short` 1 time(s)"]
        );
        assert!(leaks("lt-app", b"at /leafturn/src/lib.rs", &paths).is_empty());
    }
}
