//! A profile's scripts folder and the reviews saved beside it.

use std::collections::BTreeSet;
use std::fs;

use lt_script::registry::{
    MAX_SCRIPTS, MAX_STORE_BYTES, ParseError, Review, Reviews, ScanError, Store, review_lines,
    scan, sha256_hex, visible,
};
use lt_script::{Grant, MAX_SOURCE_BYTES, Script};

fn grants(grants: &[Grant]) -> BTreeSet<Grant> {
    grants.iter().copied().collect()
}

fn hex(digest: [u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn a_missing_folder_has_no_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let scan = scan(&dir.path().join("scripts")).unwrap();
    assert!(scan.files.is_empty());
    assert_eq!(scan.omitted, 0);
}

#[test]
fn the_scan_lists_luau_files_by_name_and_reads_their_text() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path();
    fs::write(folder.join("b.luau"), "local b = 1\n").unwrap();
    fs::write(folder.join("a.luau"), "\u{feff}local a = 1\n").unwrap();
    // Only the exact extension names a script, so two spellings of one
    // stem cannot both claim it.
    fs::write(folder.join("c.LUAU"), "").unwrap();
    fs::write(folder.join("notes.txt"), "").unwrap();
    fs::write(folder.join(".luau"), "").unwrap();
    fs::create_dir(folder.join("d.luau")).unwrap();
    fs::write(folder.join("big.luau"), " ".repeat(MAX_SOURCE_BYTES + 1)).unwrap();
    fs::write(folder.join("latin.luau"), b"-- caf\xe9\n").unwrap();
    let scan = scan(folder).unwrap();
    let listed: Vec<_> = scan
        .files
        .iter()
        .map(|found| (found.name.as_str(), found.stem.as_str(), found.text.clone()))
        .collect();
    assert_eq!(
        listed,
        [
            ("a.luau", "a", Ok("\u{feff}local a = 1\n".to_owned())),
            ("b.luau", "b", Ok("local b = 1\n".to_owned())),
            ("big.luau", "big", Err(ScanError::TooLarge)),
            ("d.luau", "d", Err(ScanError::NotAFile)),
            ("latin.luau", "latin", Err(ScanError::NotUtf8)),
        ]
    );
    assert_eq!(scan.omitted, 0);
    assert_eq!(
        ScanError::TooLarge.to_string(),
        format!("the file has more than {MAX_SOURCE_BYTES} bytes")
    );
}

// Apple systems have no `mknodat` to make the pipe with.
#[cfg(target_os = "linux")]
#[test]
fn the_scan_follows_links_to_files_but_never_waits_on_a_pipe() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("scripts");
    fs::create_dir(&folder).unwrap();
    fs::write(dir.path().join("kept.lua"), "local kept = 1\n").unwrap();
    symlink(dir.path().join("kept.lua"), folder.join("linked.luau")).unwrap();
    let fifo = folder.join("pipe.luau");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .unwrap();
    let scan = scan(&folder).unwrap();
    let listed: Vec<_> = scan
        .files
        .iter()
        .map(|found| (found.stem.as_str(), found.text.clone()))
        .collect();
    assert_eq!(
        listed,
        [
            ("linked", Ok("local kept = 1\n".to_owned())),
            ("pipe", Err(ScanError::NotAFile)),
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_file_name_that_is_not_utf8_is_listed_as_an_error() {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().unwrap();
    let name = std::ffi::OsStr::from_bytes(b"bad\xff.luau");
    fs::write(dir.path().join(name), "").unwrap();
    let scan = scan(dir.path()).unwrap();
    assert_eq!(scan.files.len(), 1);
    assert_eq!(scan.files[0].name, "bad\u{fffd}.luau");
    assert_eq!(scan.files[0].text, Err(ScanError::NameNotUtf8));
}

#[test]
fn the_scan_reads_at_most_its_limit_of_files() {
    let dir = tempfile::tempdir().unwrap();
    for index in 0..MAX_SCRIPTS + 3 {
        fs::write(dir.path().join(format!("s{index:04}.luau")), "").unwrap();
    }
    let scan = scan(dir.path()).unwrap();
    assert_eq!(scan.files.len(), MAX_SCRIPTS);
    assert_eq!(scan.omitted, 3);
    assert_eq!(scan.files[0].stem, "s0000");
    assert_eq!(
        scan.files.last().unwrap().stem,
        format!("s{:04}", MAX_SCRIPTS - 1)
    );
}

#[test]
fn reviews_round_trip_through_their_file() {
    let script = Script::new("Volume", "-- @grant config, message\nlocal x = 1\n").unwrap();
    let mut reviews = Reviews::default();
    reviews.insert(
        "Volume".to_owned(),
        Review {
            digest: script.digest(),
            grants: grants(&[Grant::Config, Grant::Message]),
        },
    );
    reviews.insert(
        "Quiet".to_owned(),
        Review {
            digest: [7; 32],
            grants: BTreeSet::new(),
        },
    );
    let bytes = reviews.to_bytes();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(text.contains(&hex(script.digest())), "{text}");
    assert_eq!(sha256_hex(&script.digest()), hex(script.digest()));
    assert!(text.contains("\"config\""), "{text}");
    assert_eq!(Reviews::parse(&bytes), Ok(reviews.clone()));
    assert_eq!(
        reviews.get("Volume").map(|review| &review.grants),
        Some(&grants(&[Grant::Config, Grant::Message]))
    );
    assert_eq!(
        reviews.stems().collect::<Vec<_>>(),
        ["Quiet", "Volume"],
        "stems are in order"
    );
}

#[test]
fn a_doubtful_record_reviews_nothing_for_its_stem() {
    let good = hex([1; 32]);
    let upper = hex([0xab; 32]).to_uppercase();
    let text = format!(
        r#"{{"version":1,"reviews":[
            {{"stem":"Good","sha256":"{good}","grants":["config"]}},
            {{"stem":"Twice","sha256":"{good}","grants":[]}},
            {{"stem":"Twice","sha256":"{good}","grants":[]}},
            {{"stem":"Upper","sha256":"{upper}","grants":[]}},
            {{"stem":"Short","sha256":"abc","grants":[]}},
            {{"stem":"Grant","sha256":"{good}","grants":["files"]}},
            {{"stem":"Again","sha256":"{good}","grants":["config","config"]}},
            {{"stem":"Extra","sha256":"{good}","grants":[],"more":true}},
            {{"stem":7,"sha256":"{good}","grants":[]}},
            {{"stem":"a/b","sha256":"{good}","grants":[]}}
        ]}}"#
    );
    let reviews = Reviews::parse(text.as_bytes()).unwrap();
    assert_eq!(reviews.stems().collect::<Vec<_>>(), ["Good"]);
    assert_eq!(
        reviews.get("Good"),
        Some(&Review {
            digest: [1; 32],
            grants: grants(&[Grant::Config]),
        })
    );
}

#[test]
fn a_review_file_in_another_form_is_refused_and_kept() {
    assert_eq!(
        Reviews::parse(br#"{"version":2,"reviews":[]}"#),
        Err(ParseError::Version(2))
    );
    assert_eq!(
        Reviews::parse(br#"{"version":2,"records":{},"more":1}"#),
        Err(ParseError::Version(2)),
        "a newer form is named by its version"
    );
    assert_eq!(
        ParseError::Version(2).to_string(),
        "the review file is version 2; this Leafturn reads version 1"
    );
    for broken in [
        &b"not json"[..],
        br#"{"reviews":[]}"#,
        br#"{"version":1,"reviews":[],"more":1}"#,
        br#"[]"#,
    ] {
        assert!(
            matches!(Reviews::parse(broken), Err(ParseError::Malformed(_))),
            "{}",
            String::from_utf8_lossy(broken)
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script-reviews.json");
    let newer = br#"{"version":2,"reviews":[]}"#;
    fs::write(&path, newer).unwrap();
    let store = Store::new(path.clone());
    let error = store.load().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("version 2"), "{error}");
    assert!(store.update(|_| {}).is_err());
    assert_eq!(
        fs::read(&path).unwrap(),
        newer,
        "the file is left as it was"
    );
}

#[test]
fn the_store_updates_the_file_as_it_is_now() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile").join("script-reviews.json");
    let store = Store::new(path.clone());
    assert_eq!(store.load().unwrap(), Reviews::default());
    let first = Review {
        digest: [1; 32],
        grants: grants(&[Grant::Message]),
    };
    let saved = store
        .update(|reviews| reviews.insert("A".to_owned(), first.clone()))
        .unwrap();
    assert_eq!(saved.get("A"), Some(&first));
    // Another process withdraws A and approves B; this one's next edit
    // starts from what is on disk, so it neither restores A nor loses B.
    let mut other = Reviews::default();
    other.insert(
        "B".to_owned(),
        Review {
            digest: [2; 32],
            grants: BTreeSet::new(),
        },
    );
    fs::write(&path, other.to_bytes()).unwrap();
    let saved = store
        .update(|reviews| {
            reviews.remove("C");
        })
        .unwrap();
    assert_eq!(saved, other);
    assert_eq!(store.load().unwrap(), other);
    assert!(
        fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .all(|name| name == "script-reviews.json" || name == "script-reviews.json.lock"),
        "no temporary file is left behind"
    );
}

#[test]
fn an_oversized_store_is_refused_rather_than_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script-reviews.json");
    fs::write(&path, vec![b' '; MAX_STORE_BYTES + 1]).unwrap();
    let store = Store::new(path);
    let error = store.load().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert!(store.update(|_| {}).is_err(), "an edit cannot overwrite it");
}

#[test]
fn review_lines_split_where_luau_does_and_show_hidden_characters() {
    let source = "-- @name Safe\rnv.Command.NextPage:Execute()\r\nlocal a = \"\u{202e}x\u{200b}\"\n\tlocal b = '\u{7}'\n\u{feff}";
    assert_eq!(
        review_lines(source),
        [
            "-- @name Safe",
            "nv.Command.NextPage:Execute()",
            "local a = \"<U+202E>x<U+200B>\"",
            "    local b = '<U+0007>'",
            "<U+FEFF>",
        ]
    );
    assert_eq!(review_lines(""), [""]);
    assert_eq!(visible("OnStartup\u{200b}.luau"), "OnStartup<U+200B>.luau");
    assert_eq!(review_lines("a\n"), ["a", ""]);
}

/// Another user who could open the reviews' lock file could hold it and
/// stall every review, so a review leaves it this user's alone.
#[cfg(unix)]
#[test]
fn a_review_leaves_its_lock_file_private() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script-reviews.json");
    let lock = dir.path().join("script-reviews.json.lock");
    fs::write(&lock, "").unwrap();
    fs::set_permissions(&lock, fs::Permissions::from_mode(0o644)).unwrap();
    Store::new(path.clone()).update(|_| {}).unwrap();
    assert_eq!(fs::metadata(&lock).unwrap().mode() & 0o7777, 0o600);
    fs::remove_file(&lock).unwrap();
    Store::new(path).update(|_| {}).unwrap();
    assert_eq!(fs::metadata(&lock).unwrap().mode() & 0o7777, 0o600);
}

/// A link planted at the lock file is refused, the refusal names it, and
/// nothing is made where it points.
#[cfg(unix)]
#[test]
fn a_link_at_the_reviews_lock_file_is_refused_and_named() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script-reviews.json");
    let lock = dir.path().join("script-reviews.json.lock");
    let elsewhere = dir.path().join("elsewhere");
    std::os::unix::fs::symlink(&elsewhere, &lock).unwrap();
    let error = Store::new(path.clone()).update(|_| {}).unwrap_err();
    let message = error.to_string();
    assert!(message.contains(&lock.display().to_string()), "{message}");
    assert!(message.contains("symbolic link"), "{message}");
    assert!(!elsewhere.exists());
    assert!(!path.exists());
}
