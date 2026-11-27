//! Per-book `spread.shift` persistence across reopen, relink and journal restarts.

use std::time::Duration;

use lt_catalog::{
    journal::{Journal, JournalConfig},
    library::Timestamp,
    store::{Catalog, ReadingMemory, StoreError},
};
use lt_core::book_setting::BookSetting;

const NEVER: JournalConfig = JournalConfig {
    quiet: Duration::from_secs(3600),
    ceiling: Duration::from_secs(7200),
    save_history: true,
};

#[test]
fn spread_shift_defaults_to_none_and_persists_across_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let book_a = directory.path().join("volume-1.cbz");
    let book_b = directory.path().join("volume-2.cbz");

    let mut catalog = Catalog::open(&database).unwrap();
    let (id_a, id_b) = catalog
        .write(|writer| {
            let a = writer.native_book(&book_a)?;
            let b = writer.native_book(&book_b)?;
            assert_eq!(writer.spread_shift(a)?, None);
            writer.set_spread_shift(a, Some(true))?;
            writer.set_spread_shift(b, Some(false))?;
            assert_eq!(writer.spread_shift(a)?, Some(true));
            assert_eq!(writer.spread_shift(b)?, Some(false));
            Ok((a, b))
        })
        .unwrap();
    assert_eq!(catalog.spread_shift(id_a).unwrap(), Some(true));
    assert_eq!(catalog.spread_shift(id_b).unwrap(), Some(false));
    assert_eq!(
        catalog.book(id_a).unwrap().unwrap().spread_shift,
        Some(true)
    );
    assert_eq!(
        catalog.book(id_b).unwrap().unwrap().spread_shift,
        Some(false)
    );
    drop(catalog);

    // Reopen from disk: per-book spread.shift values survive intact.
    let mut catalog = Catalog::open(&database).unwrap();
    assert_eq!(catalog.spread_shift(id_a).unwrap(), Some(true));
    assert_eq!(catalog.spread_shift(id_b).unwrap(), Some(false));

    // Clearing restores default (None) without removing the book.
    catalog
        .write(|writer| writer.set_spread_shift(id_a, None))
        .unwrap();
    assert_eq!(catalog.spread_shift(id_a).unwrap(), None);
    assert!(catalog.book(id_a).unwrap().is_some());
}

#[test]
fn the_journal_saves_spread_shift_only_with_history_and_preserves_it_on_relink() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite");
    let path = directory.path().join("manga.cbz");

    let journal = Journal::start(
        Catalog::open(&database).unwrap(),
        JournalConfig {
            save_history: false,
            ..NEVER
        },
    );
    let handle = journal.handle();
    assert_eq!(handle.spread_shift(path.clone()).unwrap(), None);
    handle.set_spread_shift(path.clone(), Some(true)).unwrap();
    assert_eq!(handle.spread_shift(path.clone()).unwrap(), None);
    handle.set_save_history(true);
    // Clearing an unseen book creates no row.
    handle.set_spread_shift(path.clone(), None).unwrap();
    assert_eq!(handle.spread_shift(path.clone()).unwrap(), None);
    assert_eq!(
        Catalog::open(&database)
            .unwrap()
            .find_native(&path)
            .unwrap(),
        None
    );

    handle.set_spread_shift(path.clone(), Some(true)).unwrap();
    assert_eq!(handle.spread_shift(path.clone()).unwrap(), Some(true));
    journal.close().unwrap();

    // Restart journal and verify spread.shift restores cleanly.
    let journal = Journal::start(Catalog::open(&database).unwrap(), NEVER);
    let handle = journal.handle();
    assert_eq!(handle.spread_shift(path.clone()).unwrap(), Some(true));
    handle.set_save_history(false);
    handle.set_spread_shift(path.clone(), Some(false)).unwrap();
    assert_eq!(handle.spread_shift(path.clone()).unwrap(), Some(true));
    handle.set_save_history(true);
    handle.set_spread_shift(path.clone(), Some(false)).unwrap();
    assert_eq!(handle.spread_shift(path.clone()).unwrap(), Some(false));
    journal.close().unwrap();

    // Relinking merges spread.shift onto the surviving record.
    let mut catalog = Catalog::open(&database).unwrap();
    let moved = directory.path().join("moved.cbz");
    let survivor = catalog
        .write(|writer| {
            let legacy = writer.neeview_book(r"D:\manga.cbz", None)?;
            writer.set_spread_shift(legacy, Some(true))?;
            writer.set_memory(
                legacy,
                &ReadingMemory {
                    setting: BookSetting::default(),
                    shuffle: None,
                    occurrence: None,
                    half: None,
                },
                Some(Timestamp(50)),
            )?;
            let target = writer.native_book(&moved)?;
            let survivor = writer.relink(legacy, &moved)?;
            assert_eq!(survivor, target);
            Ok(survivor)
        })
        .unwrap();
    assert_eq!(catalog.spread_shift(survivor).unwrap(), Some(true));

    // Unknown book fails cleanly.
    let missing = catalog.write(|writer| {
        let id = writer.native_book(&directory.path().join("tmp.cbz"))?;
        writer.relink(id, &moved)?;
        writer.set_spread_shift(id, Some(true))
    });
    assert!(matches!(missing, Err(StoreError::UnknownBook(_))));
}
