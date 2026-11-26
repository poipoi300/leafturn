//! NeeView 46.3 import: a backup ZIP, or a profile's save files directly.
//!
//! A backup goes through the bounded ZIP reader first, so its JSON is seldom
//! reached once a mutation breaks a CRC. The profile target therefore takes
//! the save files themselves, several to an input: each starts on a line of
//! its own that reads `@@ ` and the file's name inside the profile, and the
//! bytes up to the next such line are its contents.
//!
//! ```text
//! @@ UserSetting.json
//! { "Format": "NeeView.UserSetting/46.3.0", "Config": {} }
//! @@ Playlists\Default.nvpls
//! { "Format": "NeeView.Playlist/46.3.0", "Items": [] }
//! ```
//!
//! Either way the import is staged twice, which must give the same plan,
//! and applied twice to an empty profile, where the second application must
//! change nothing: an import is idempotent. A backup is read within tighter
//! limits than an import's, as `zip_archive` reads archives: a few kilobytes
//! of deflated JSON still expand to megabytes, and parsing those takes many
//! times their size again.

use std::io::{Cursor, Write};

use lt_settings::neeview::paths::{Entry, PathMap, PathStyle, Probe};
use lt_settings::neeview::schema::Schema;
use lt_settings::neeview::source::{Limits, Profile};
use lt_settings::neeview::{StagedProfile, dry_run};

use crate::Verdict;

/// Marks the line that starts a file in the profile layout.
const MARKER: &[u8] = b"@@ ";
/// What a backup may expand to here.
const LIMITS: Limits = Limits {
    archive_bytes: 4 << 20,
    file_bytes: 4 << 20,
    total_bytes: 8 << 20,
    entries: 1024,
};

pub(crate) fn backup(data: &[u8]) -> Verdict {
    match Profile::from_zip_within(Cursor::new(data), LIMITS) {
        Ok(profile) => stage(&profile),
        Err(_) => Verdict::Rejected,
    }
}

pub(crate) fn profile(data: &[u8]) -> Verdict {
    stage(&Profile::from_files(files(data)))
}

/// The files of the profile layout, in input order.
fn files(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut starts: Vec<usize> = data
        .windows(MARKER.len() + 1)
        .enumerate()
        .filter(|&(_, window)| window[0] == b'\n' && &window[1..] == MARKER)
        .map(|(at, _)| at + 1)
        .collect();
    if data.starts_with(MARKER) {
        starts.insert(0, 0);
    }
    starts
        .iter()
        .enumerate()
        .filter_map(|(i, &start)| {
            let end = starts.get(i + 1).map_or(data.len(), |&next| next - 1);
            let file = &data[start + MARKER.len()..end.max(start + MARKER.len())];
            let (name, contents) = match file.iter().position(|&byte| byte == b'\n') {
                Some(newline) => (&file[..newline], &file[newline + 1..]),
                None => (file, &[][..]),
            };
            let name = std::str::from_utf8(name).ok()?;
            Some((name.to_owned(), contents.to_vec()))
        })
        .collect()
}

/// Finds archives, and treats a path as a folder when its length is a
/// multiple of three, so that a probe answers all three ways.
struct Shelf;

impl Probe for Shelf {
    fn find(&self, native: &str) -> Option<Entry> {
        if native.ends_with(".zip") || native.ends_with(".cbz") {
            Some(Entry::File)
        } else if native.len().is_multiple_of(3) {
            Some(Entry::Directory)
        } else {
            None
        }
    }
}

fn stage(profile: &Profile) -> Verdict {
    let mut map = PathMap::new(PathStyle::Posix);
    for rule in [
        r"C:\=/mnt/c",
        r"D:\Books=/srv/books",
        r"\\nas\comics=/mnt/nas",
    ] {
        map.add_rule(rule).expect("a valid rule");
    }
    let schema = Schema::neeview_46_3();
    let Ok(plan) = dry_run(profile, schema, &map, Some(&Shelf)) else {
        return Verdict::Rejected;
    };
    let again = dry_run(profile, schema, &map, Some(&Shelf));
    assert!(
        again.is_ok_and(|again| again == plan),
        "two dry runs of one profile differ"
    );
    write!(std::io::sink(), "{}", plan.report).expect("a report prints");
    let mut staged = StagedProfile::default();
    let _ = plan.apply(&mut staged);
    let second = plan.apply(&mut staged);
    assert!(
        second.is_noop(),
        "a second application changed the profile: {second:?}"
    );
    Verdict::Accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_layout_splits_on_marker_lines() {
        let data = b"@@ History.json\n{}\n@@ Bad\xff\nx\n@@ Empty\n@@ Last";
        let files = files(data);
        let names: Vec<_> = files.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["History.json", "Empty", "Last"]);
        assert_eq!(files[0].1, b"{}");
        assert!(files[1].1.is_empty() && files[2].1.is_empty());
        assert!(super::files(b"no marker").is_empty());
    }

    #[test]
    fn an_empty_profile_stages_nothing_twice() {
        assert_eq!(profile(b""), Verdict::Accepted);
        assert_eq!(backup(b"not a zip"), Verdict::Rejected);
        assert_eq!(Shelf.find("/a/b.cbz"), Some(Entry::File));
        assert_eq!(Shelf.find("abc"), Some(Entry::Directory));
        assert_eq!(Shelf.find("ab"), None);
    }
}
