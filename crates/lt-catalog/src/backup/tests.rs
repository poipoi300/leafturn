use super::*;

/// A library and its journal as a restore sets them aside: the journal
/// first, each to the name SQLite pairs with the set-aside library.
fn library_unit(directory: &Path) -> Vec<(PathBuf, PathBuf)> {
    [
        (
            "library.sqlite-journal",
            "library.sqlite.pre-restore-journal",
        ),
        ("library.sqlite", "library.sqlite.pre-restore"),
    ]
    .into_iter()
    .map(|(path, previous)| (directory.join(path), directory.join(previous)))
    .collect()
}

/// Puts a full folder at `path`, so nothing can be renamed onto it.
fn block(path: &Path) {
    fs::create_dir(path).unwrap();
    fs::write(path.join("blocker"), "x").unwrap();
}

/// What each file held under a temporary name holds, sorted.
fn held(directory: &Path) -> Vec<String> {
    let mut held: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".leafturn-earlier-")
        })
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    held.sort();
    held
}

/// Undoes `swaps` after a swap failure and returns the files it reports
/// left, as sorted pairs of file names, where each temporary name reads
/// `held`.
fn left_after_undo(swaps: Swaps) -> Vec<(String, String)> {
    let failure = BackupError::Format("the swap failed".into());
    let error = swaps.undo(failure);
    let message = error.to_string();
    assert!(
        message.starts_with(
            "not a Leafturn profile backup: the swap failed; putting the files back left "
        ),
        "{message}"
    );
    let BackupError::NotPutBack { source, left } = error else {
        panic!("every file went back");
    };
    assert!(matches!(*source, BackupError::Format(_)));
    let name = |path: &Path| {
        let name = path.file_name().unwrap().to_string_lossy();
        if name.starts_with(".leafturn-earlier-") {
            "held".to_owned()
        } else {
            name.into_owned()
        }
    };
    let mut left: Vec<_> = left
        .iter()
        .map(|(belongs, is)| (name(belongs), name(is)))
        .collect();
    left.sort();
    left
}

fn pairs(names: &[(&str, &str)]) -> Vec<(String, String)> {
    names
        .iter()
        .map(|&(belongs, is)| (belongs.to_owned(), is.to_owned()))
        .collect()
}

#[test]
fn a_unit_that_goes_back_whole_reports_the_swap_failure_alone() {
    let directory = tempfile::tempdir().unwrap();
    let unit = library_unit(directory.path());
    fs::write(&unit[0].0, "journal").unwrap();
    fs::write(&unit[1].0, "library").unwrap();
    fs::write(&unit[1].1, "earlier library").unwrap();
    let mut swaps = Swaps::default();
    swaps.set_aside(&unit).unwrap();

    let failure = BackupError::Format("the swap failed".into());
    assert!(matches!(swaps.undo(failure), BackupError::Format(_)));
    assert_eq!(fs::read_to_string(&unit[0].0).unwrap(), "journal");
    assert_eq!(fs::read_to_string(&unit[1].0).unwrap(), "library");
    assert_eq!(fs::read_to_string(&unit[1].1).unwrap(), "earlier library");
    assert!(held(directory.path()).is_empty());
}

#[test]
fn an_earlier_file_never_replaces_one_that_could_not_be_put_back() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("library.sqlite");
    let previous = directory.path().join("library.sqlite.pre-restore");
    fs::write(&path, "current library").unwrap();
    fs::write(&previous, "earlier library").unwrap();
    let mut swaps = Swaps::default();
    swaps
        .set_aside(&[(path.clone(), previous.clone())])
        .unwrap();
    // A full folder now holds the library's name, so the current library
    // cannot go back to it.
    block(&path);

    assert_eq!(
        left_after_undo(swaps),
        pairs(&[
            ("library.sqlite", "library.sqlite.pre-restore"),
            ("library.sqlite.pre-restore", "held"),
        ])
    );
    assert_eq!(fs::read_to_string(&previous).unwrap(), "current library");
    assert_eq!(held(directory.path()), ["earlier library"]);
}

#[test]
fn a_library_that_cannot_go_back_keeps_its_journal_beside_it() {
    let directory = tempfile::tempdir().unwrap();
    let unit = library_unit(directory.path());
    fs::write(&unit[0].0, "journal").unwrap();
    fs::write(&unit[1].0, "library").unwrap();
    let mut swaps = Swaps::default();
    swaps.set_aside(&unit).unwrap();
    block(&unit[1].0);

    assert_eq!(
        left_after_undo(swaps),
        pairs(&[
            ("library.sqlite", "library.sqlite.pre-restore"),
            (
                "library.sqlite-journal",
                "library.sqlite.pre-restore-journal"
            ),
        ])
    );
    assert_eq!(fs::read_to_string(&unit[1].1).unwrap(), "library");
    assert_eq!(fs::read_to_string(&unit[0].1).unwrap(), "journal");
    assert!(!unit[0].0.exists());
}

#[test]
fn a_journal_that_cannot_go_back_takes_its_library_aside_again() {
    let directory = tempfile::tempdir().unwrap();
    let unit = library_unit(directory.path());
    fs::write(&unit[0].0, "journal").unwrap();
    fs::write(&unit[1].0, "library").unwrap();
    let mut swaps = Swaps::default();
    swaps.set_aside(&unit).unwrap();
    block(&unit[0].0);

    assert_eq!(
        left_after_undo(swaps),
        pairs(&[
            ("library.sqlite", "library.sqlite.pre-restore"),
            (
                "library.sqlite-journal",
                "library.sqlite.pre-restore-journal"
            ),
        ])
    );
    assert_eq!(fs::read_to_string(&unit[1].1).unwrap(), "library");
    assert_eq!(fs::read_to_string(&unit[0].1).unwrap(), "journal");
    assert!(!unit[1].0.exists());
}

#[test]
fn an_earlier_journal_stays_held_while_the_library_that_took_its_place_cannot_go_back() {
    // The library an earlier restore set aside is there with its journal,
    // or gone and its journal left alone.
    for earlier in [
        &["earlier journal", "earlier library"][..],
        &["earlier journal"],
    ] {
        let directory = tempfile::tempdir().unwrap();
        let unit = library_unit(directory.path());
        // This library has no journal.
        fs::write(&unit[1].0, "library").unwrap();
        for (contents, (_, previous)) in earlier.iter().zip(&unit) {
            fs::write(previous, contents).unwrap();
        }
        let mut swaps = Swaps::default();
        swaps.set_aside(&unit).unwrap();
        block(&unit[1].0);

        let mut expected = vec![
            ("library.sqlite", "library.sqlite.pre-restore"),
            ("library.sqlite.pre-restore-journal", "held"),
        ];
        if earlier.len() == 2 {
            expected.push(("library.sqlite.pre-restore", "held"));
        }
        let mut expected = pairs(&expected);
        expected.sort();
        assert_eq!(left_after_undo(swaps), expected);
        assert_eq!(fs::read_to_string(&unit[1].1).unwrap(), "library");
        assert!(!unit[0].1.exists(), "{earlier:?}");
        assert_eq!(held(directory.path()), earlier);
    }
}

#[test]
fn what_an_earlier_restore_left_goes_back_whole_or_stays_held() {
    let directory = tempfile::tempdir().unwrap();
    let unit = library_unit(directory.path());
    fs::write(&unit[1].0, "library").unwrap();
    fs::write(&unit[0].1, "earlier journal").unwrap();
    fs::write(&unit[1].1, "earlier library").unwrap();
    let mut swaps = Swaps::default();
    swaps.set_aside(&unit).unwrap();
    // The library goes back, but the earlier journal's name is taken.
    block(&unit[0].1);

    assert_eq!(
        left_after_undo(swaps),
        pairs(&[
            ("library.sqlite.pre-restore", "held"),
            ("library.sqlite.pre-restore-journal", "held"),
        ])
    );
    assert_eq!(fs::read_to_string(&unit[1].0).unwrap(), "library");
    assert!(!unit[1].1.exists());
    assert_eq!(
        held(directory.path()),
        ["earlier journal", "earlier library"]
    );
}

#[test]
fn every_earlier_file_is_kept_when_the_first_cannot_go_back() {
    let directory = tempfile::tempdir().unwrap();
    let path = |name: &str| directory.path().join(name);
    let unit = [
        (path("a"), path("a.pre-restore")),
        (path("b"), path("b.pre-restore")),
    ];
    fs::write(&unit[0].0, "a").unwrap();
    fs::write(&unit[0].1, "earlier a").unwrap();
    fs::write(&unit[1].1, "earlier b").unwrap();
    let mut swaps = Swaps::default();
    swaps.set_aside(&unit).unwrap();
    // The last earlier file held goes back first, and its name is taken.
    block(&unit[1].1);

    assert_eq!(
        left_after_undo(swaps),
        pairs(&[("a.pre-restore", "held"), ("b.pre-restore", "held")])
    );
    assert_eq!(fs::read_to_string(&unit[0].0).unwrap(), "a");
    assert!(!unit[0].1.exists());
    assert_eq!(held(directory.path()), ["earlier a", "earlier b"]);
}
