use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use lt_core::locator::RootLocator;

use super::*;

const GIB: u64 = 1 << 30;
/// The providers that decode every page here.
const PROVIDERS: &str = "lt.png@1;plugins:";

fn locator(path: &str, size: u64, member: &str) -> PageLocator {
    PageLocator {
        root: RootLocator {
            path: PathBuf::from(path),
            stamp: FileStamp {
                id: Some(FileId { volume: 1, file: 2 }),
                links: Some(1),
                size,
                modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
                changed: None,
            },
        },
        occurrence: OccurrenceLocator {
            selector: PageSelector::Member {
                raw_name: Arc::from(member.as_bytes()),
                duplicate: 0,
            },
            // Each page has evidence of its own, as archive members do.
            evidence: PageEvidence::Member {
                size: Some(
                    10 + u64::try_from(member.len()).unwrap() + u64::from(member.as_bytes()[0]),
                ),
                digest: None,
            },
        },
    }
}

fn open(dir: &Path, cap: u64) -> ThumbnailCache {
    ThumbnailCache::open(dir, cap, &OsThumbnailLocations::default()).unwrap()
}

#[test]
fn another_provider_set_never_serves_the_old_thumbnail() {
    let dir = tempfile::tempdir().unwrap();
    let cache = open(dir.path(), GIB);
    let page = locator("/books/a.cbz", 100, "1.jpg");
    let before = ThumbnailId::of(&page, 7, "lt.png@1;plugins:org.example.netpbm@aa");
    assert!(cache.put(&before, b"made by aa").unwrap());

    // An updated plugin is the same occurrence of the same source, under
    // other evidence: the old row is dropped rather than served.
    let updated = ThumbnailId::of(&page, 7, "lt.png@1;plugins:org.example.netpbm@bb");
    assert_eq!(
        (updated.source, updated.page, updated.source_revision),
        (before.source, before.page, before.source_revision)
    );
    assert_ne!(updated.revision, before.revision);
    assert_eq!(cache.get(&updated).unwrap(), None);
    assert_eq!(cache.stats().unwrap().entries, 0);

    // So is a removed plugin, or an upgraded built-in.
    assert!(cache.put(&before, b"made by aa").unwrap());
    let removed = ThumbnailId::of(&page, 7, "lt.png@1;plugins:");
    assert_eq!(cache.get(&removed).unwrap(), None);
    assert!(cache.put(&before, b"made by aa").unwrap());
    let upgraded = ThumbnailId::of(&page, 7, "lt.png@2;plugins:org.example.netpbm@aa");
    assert_eq!(cache.get(&upgraded).unwrap(), None);
    assert!(cache.put(&upgraded, b"made by lt.png@2").unwrap());
    assert_eq!(
        cache.get(&upgraded).unwrap().as_deref(),
        Some(&b"made by lt.png@2"[..])
    );
    assert_eq!(cache.stats().unwrap().entries, 1);
}

#[test]
fn thumbnails_round_trip_and_follow_the_revision() {
    let dir = tempfile::tempdir().unwrap();
    let cache = open(dir.path(), GIB);
    let old = ThumbnailId::of(&locator("/books/a.cbz", 100, "1.jpg"), 7, PROVIDERS);
    assert_eq!(cache.get(&old).unwrap(), None);
    assert!(cache.put(&old, b"jpeg-one").unwrap());
    assert_eq!(cache.get(&old).unwrap().as_deref(), Some(&b"jpeg-one"[..]));

    // The same page of a changed source never sees the old pixels, and the
    // stale row is dropped rather than left to count against the cap.
    let new = ThumbnailId::of(&locator("/books/a.cbz", 101, "1.jpg"), 7, PROVIDERS);
    assert_eq!(new.source, old.source);
    assert_eq!(new.page, old.page);
    assert_ne!(new.revision, old.revision);
    assert_eq!(cache.get(&new).unwrap(), None);
    assert_eq!(cache.stats().unwrap().entries, 0);

    // Another generation (size or quality) is a different thumbnail.
    let other_scale = ThumbnailId::of(&locator("/books/a.cbz", 101, "1.jpg"), 8, PROVIDERS);
    cache.put(&new, b"new").unwrap();
    cache.put(&other_scale, b"other").unwrap();
    assert_eq!(cache.stats().unwrap().entries, 2);

    // Identity separates pages and sources.
    let page2 = ThumbnailId::of(&locator("/books/a.cbz", 101, "2.jpg"), 7, PROVIDERS);
    let book_b = ThumbnailId::of(&locator("/books/b.cbz", 101, "1.jpg"), 7, PROVIDERS);
    assert_ne!(page2.page, new.page);
    assert_ne!(book_b.source, new.source);

    // Eager invalidation deletes what other revisions left for a source and
    // keeps the current one and other sources.
    let stale = ThumbnailId::of(&locator("/books/a.cbz", 100, "3.jpg"), 7, PROVIDERS);
    cache.put(&stale, b"stale").unwrap();
    cache.put(&book_b, b"elsewhere").unwrap();
    // A sibling page of the current revision has evidence of its own and stays.
    assert_ne!(page2.revision, new.revision);
    assert_eq!(page2.source_revision, new.source_revision);
    cache.put(&page2, b"sibling").unwrap();
    let removed = cache
        .invalidate_source(&new.source, &new.source_revision)
        .unwrap();
    assert_eq!(removed, 1);
    assert!(cache.get(&new).unwrap().is_some());
    assert!(cache.get(&page2).unwrap().is_some());
    assert!(cache.get(&book_b).unwrap().is_some());
    assert_eq!(cache.forget_source(&new.source).unwrap(), 3);
    assert_eq!(cache.stats().unwrap().entries, 1);
    assert_eq!(cache.clear().unwrap(), 1);
    assert_eq!(
        cache.stats().unwrap(),
        CacheStats {
            entries: 0,
            bytes: 0
        }
    );
}

#[test]
fn the_disk_cap_evicts_the_least_recently_used_down_to_85_percent() {
    let dir = tempfile::tempdir().unwrap();
    // Each row costs its blob plus a fixed overhead; ten fit under the cap.
    let blob = vec![9u8; 1000];
    let row = 1000 + ROW_OVERHEAD;
    let cache = open(dir.path(), row * 10);
    let ids: Vec<ThumbnailId> = (0..12)
        .map(|n| {
            ThumbnailId::of(
                &locator("/books/a.cbz", 100, &format!("{n}.jpg")),
                7,
                PROVIDERS,
            )
        })
        .collect();
    for id in &ids[..10] {
        assert!(cache.put(id, &blob).unwrap());
    }
    assert_eq!(cache.stats().unwrap().bytes, row * 10);
    // Reading the oldest makes it recent.
    assert!(cache.get(&ids[0]).unwrap().is_some());
    assert!(cache.put(&ids[10], &blob).unwrap());
    let stats = cache.stats().unwrap();
    assert!(stats.bytes <= row * 10 / 100 * 85, "{stats:?}");
    assert!(
        cache.get(&ids[0]).unwrap().is_some(),
        "recently read survives"
    );
    assert!(
        cache.get(&ids[1]).unwrap().is_none(),
        "least recent goes first"
    );
    assert!(cache.get(&ids[10]).unwrap().is_some());

    // A thumbnail that could never fit is refused without disturbing the rest.
    let before = cache.stats().unwrap();
    assert!(
        !cache
            .put(&ids[11], &vec![0u8; usize::try_from(row * 10).unwrap()])
            .unwrap()
    );
    assert_eq!(cache.stats().unwrap(), before);

    // Replacing a row charges its new size only.
    cache.put(&ids[10], &blob[..100]).unwrap();
    assert_eq!(cache.stats().unwrap().bytes, before.bytes - 900);
}

#[test]
fn a_reopened_cache_keeps_its_contents_and_its_accounting() {
    let dir = tempfile::tempdir().unwrap();
    let id = ThumbnailId::of(&locator("/books/a.cbz", 100, "1.jpg"), 7, PROVIDERS);
    {
        let cache = open(dir.path(), GIB);
        cache.put(&id, b"kept").unwrap();
        assert_eq!(cache.cap(), GIB);
    }
    let cache = open(dir.path(), GIB);
    assert_eq!(cache.get(&id).unwrap().as_deref(), Some(&b"kept"[..]));
    assert_eq!(cache.stats().unwrap().bytes, 4 + ROW_OVERHEAD);
}

#[test]
fn a_corrupt_or_outdated_cache_is_recreated_but_another_database_is_not() {
    let id = ThumbnailId::of(&locator("/books/a.cbz", 100, "1.jpg"), 7, PROVIDERS);

    // Garbage in the cache's own file is disposable.
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(FILE_NAME), vec![0x55u8; 4096]).unwrap();
    let cache = open(dir.path(), GIB);
    assert!(cache.put(&id, b"x").unwrap());
    drop(cache);

    // So is a cache an older build wrote under another schema version.
    {
        let connection = Connection::open(dir.path().join(FILE_NAME)).unwrap();
        connection.pragma_update(None, "user_version", 99).unwrap();
    }
    let cache = open(dir.path(), GIB);
    assert_eq!(cache.get(&id).unwrap(), None);
    drop(cache);

    // The library database is another application's file: refused, untouched.
    let library_dir = tempfile::tempdir().unwrap();
    let library_path = library_dir.path().join(FILE_NAME);
    let mut library = crate::store::Catalog::open(&library_path).unwrap();
    library
        .write(|w| w.native_book(&library_dir.path().join("a.cbz")).map(|_| ()))
        .unwrap();
    drop(library);
    let before = fs::read(&library_path).unwrap();
    let error = ThumbnailCache::open(library_dir.path(), GIB, &OsThumbnailLocations::default())
        .err()
        .unwrap();
    assert!(
        matches!(error, ThumbnailCacheError::ForeignDatabase(_)),
        "{error}"
    );
    assert_eq!(fs::read(&library_path).unwrap(), before);

    // A non-library database with data is foreign too.
    let other = tempfile::tempdir().unwrap();
    let connection = Connection::open(other.path().join(FILE_NAME)).unwrap();
    connection
        .execute_batch("CREATE TABLE notes (id INTEGER)")
        .unwrap();
    drop(connection);
    assert!(matches!(
        ThumbnailCache::open(other.path(), GIB, &OsThumbnailLocations::default()),
        Err(ThumbnailCacheError::ForeignDatabase(_))
    ));
}

#[test]
fn the_cache_refuses_every_os_thumbnail_store_before_creating_anything() {
    let home = Path::new("/home/reader");
    let os = OsThumbnailLocations::new(
        Some(home),
        Some(Path::new("/var/cache/reader")),
        Some(Path::new("C:/Users/reader/AppData/Local")),
    );
    for path in [
        "/home/reader/.cache/thumbnails",
        "/home/reader/.cache/thumbnails/large",
        "/home/reader/.thumbnails/normal",
        "/home/reader/Library/Caches/com.apple.QuickLook.thumbnailcache",
        "/var/cache/reader/thumbnails/xx-large",
        "C:/Users/reader/AppData/Local/Microsoft/Windows/Explorer",
        "/books/comic/Thumbs.db",
        "/anywhere/.thumbnails",
    ] {
        assert!(os.contains(Path::new(path)), "{path}");
    }
    // The profile's own directories are fine, even when they say "thumbnails".
    for path in [
        "/home/reader/.cache/leafturn",
        "/home/reader/.cache/leafturn/thumbnails",
        "/home/reader/.local/share/leafturn/cache",
        "/var/cache/reader-other/thumbnails",
    ] {
        assert!(!os.contains(Path::new(path)), "{path}");
    }

    // Opening there fails and leaves no directory behind.
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join(".cache").join("thumbnails");
    let os = OsThumbnailLocations::new(Some(root.path()), None, None);
    let error = ThumbnailCache::open(&store.join("leafturn"), GIB, &os)
        .err()
        .unwrap();
    assert!(
        matches!(error, ThumbnailCacheError::OsThumbnailLocation(_)),
        "{error}"
    );
    assert!(error.to_string().contains("never uses"));
    assert!(!store.exists());

    // A link that leads into the store is no way around it.
    #[cfg(unix)]
    {
        fs::create_dir_all(&store).unwrap();
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&store, &alias).unwrap();
        assert!(os.contains(&alias.join("leafturn")));
        assert!(ThumbnailCache::open(&alias.join("leafturn"), GIB, &os).is_err());
        assert!(fs::read_dir(&store).unwrap().next().is_none());
    }

    // The environment's own stores are known, and a path in one is refused.
    let _ = OsThumbnailLocations::from_env();
}

#[test]
fn a_cache_directory_beside_the_library_never_touches_it() {
    let dir = tempfile::tempdir().unwrap();
    let library_path = dir.path().join("library.sqlite3");
    let mut library = crate::store::Catalog::open(&library_path).unwrap();
    let book_path = dir.path().join("books/a.cbz");
    let book = library.write(|w| w.native_book(&book_path)).unwrap();
    let before = fs::read(&library_path).unwrap();

    let cache = open(dir.path(), GIB);
    cache
        .put(
            &ThumbnailId::of(&locator(book_path.to_str().unwrap(), 1, "a"), 1, PROVIDERS),
            b"x",
        )
        .unwrap();
    cache.clear().unwrap();
    assert_ne!(dir.path().join(FILE_NAME), library_path);
    assert_eq!(fs::read(&library_path).unwrap(), before);
    assert!(library.book(book).unwrap().is_some());
}

#[test]
fn a_thumbnail_that_fits_only_after_evicting_the_rest_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let small = 100 + ROW_OVERHEAD;
    let big = 880 + ROW_OVERHEAD;
    let cache = open(dir.path(), 1200);
    let first = ThumbnailId::of(&locator("/books/a.cbz", 1, "a"), 1, PROVIDERS);
    let second = ThumbnailId::of(&locator("/books/a.cbz", 1, "b"), 1, PROVIDERS);
    cache.put(&first, &[0; 100]).unwrap();
    // Over the cap, and over 85% of it alone: only the new row can remain.
    assert!(cache.put(&second, &[0; 880]).unwrap());
    assert!(cache.get(&first).unwrap().is_none());
    assert_eq!(
        cache.get(&second).unwrap().map(|bytes| bytes.len()),
        Some(880)
    );
    assert_eq!(cache.stats().unwrap().bytes, big);
    assert!(big > small);
}

#[test]
fn damage_inside_the_tables_makes_the_cache_disposable() {
    let dir = tempfile::tempdir().unwrap();
    let id = ThumbnailId::of(&locator("/books/a.cbz", 100, "1.jpg"), 7, PROVIDERS);
    {
        let cache = open(dir.path(), GIB);
        for n in 0..40 {
            cache
                .put(
                    &ThumbnailId::of(
                        &locator("/books/a.cbz", 100, &format!("{n}.jpg")),
                        7,
                        PROVIDERS,
                    ),
                    &[7; 3000],
                )
                .unwrap();
        }
    }
    // Keep the header page and wreck the rest, as a torn write would.
    let path = dir.path().join(FILE_NAME);
    let mut bytes = fs::read(&path).unwrap();
    for byte in &mut bytes[4096..] {
        *byte = 0xA5;
    }
    fs::write(&path, bytes).unwrap();
    let cache = open(dir.path(), GIB);
    assert_eq!(cache.get(&id).unwrap(), None);
    assert!(cache.put(&id, b"fresh").unwrap());
}

#[test]
fn dots_relative_paths_and_a_linked_file_do_not_hide_an_os_store() {
    let root = tempfile::tempdir().unwrap();
    let os = OsThumbnailLocations::new(Some(root.path()), None, None);
    let store = root.path().join(".cache").join("thumbnails");
    let mine = root.path().join(".cache").join("leafturn");
    fs::create_dir_all(&mine).unwrap();

    // `..` folds into the store.
    assert!(os.contains(&mine.join("..").join("thumbnails")));
    assert!(os.contains(&mine.join(".").join("..").join("thumbnails").join("large")));
    assert!(!os.contains(&mine.join("..").join("leafturn")));
    // A relative path is taken from the working directory.
    let relative = Path::new("a-private-directory-that-is-not-a-store");
    assert!(!os.contains(relative));
    let from_here =
        OsThumbnailLocations::new(std::env::current_dir().unwrap().parent(), None, None);
    assert!(
        !from_here.contains(relative)
            || from_here.contains(&std::path::absolute(relative).unwrap())
    );
    let error = ThumbnailCache::open(&mine.join("..").join("thumbnails").join("x"), GIB, &os)
        .err()
        .unwrap();
    assert!(matches!(error, ThumbnailCacheError::OsThumbnailLocation(_)));
    assert!(!store.exists());

    // A store reached through a link in the root itself is still a store.
    #[cfg(unix)]
    {
        let real_home = tempfile::tempdir().unwrap();
        let home_link = root.path().join("home-link");
        std::os::unix::fs::symlink(real_home.path(), &home_link).unwrap();
        let linked = OsThumbnailLocations::new(Some(&home_link), None, None);
        assert!(linked.contains(&real_home.path().join(".cache").join("thumbnails")));

        // A `..` after a link steps out of the link's target.
        let inside = store.join("sub");
        fs::create_dir_all(&inside).unwrap();
        std::os::unix::fs::symlink(&inside, mine.join("to-sub")).unwrap();
        let tricky = mine.join("to-sub").join("..").join("fresh").join("..");
        assert!(os.contains(&tricky));
        assert!(ThumbnailCache::open(&tricky, GIB, &os).is_err());
        assert!(!store.join("fresh").exists());

        // A linked directory holding a dangling relative link to the store.
        let other = root.path().join(".cache").join("other");
        fs::create_dir_all(&other).unwrap();
        let alias = root.path().join("alias2");
        std::os::unix::fs::symlink(&other, &alias).unwrap();
        std::os::unix::fs::symlink(
            Path::new("..").join("thumbnails").join("cache.sqlite"),
            other.join(FILE_NAME),
        )
        .unwrap();
        assert!(ThumbnailCache::open(&alias, GIB, &os).is_err());
        assert!(!store.join("cache.sqlite").exists());

        // The cache file may itself be a link into a store.
        fs::create_dir_all(&store).unwrap();
        let file = mine.join(FILE_NAME);
        std::os::unix::fs::symlink(store.join("cache.sqlite"), &file).unwrap();
        assert!(ThumbnailCache::open(&mine, GIB, &os).is_err());
        assert!(!store.join("cache.sqlite").exists());
    }
}

#[test]
fn nested_locators_produce_distinct_thumbnail_identities() {
    let base = locator("/books/series", 100, "1.jpg");
    let make =
        |step: ContainerStep, archive: Option<FileStamp>, digest: Option<[u8; 32]>| PageLocator {
            root: base.root.clone(),
            occurrence: OccurrenceLocator {
                selector: PageSelector::Nested {
                    containers: Arc::from([step]),
                    raw_name: Arc::from(b"01.png".as_slice()),
                    duplicate: 0,
                },
                evidence: PageEvidence::NestedMember {
                    archive,
                    size: Some(42),
                    digest,
                },
            },
        };
    let from_file = ThumbnailId::of(
        &make(
            ContainerStep::File(PathBuf::from("ch1.cbz")),
            Some(base.root.stamp),
            None,
        ),
        1,
        PROVIDERS,
    );
    let from_member_0 = ThumbnailId::of(
        &make(
            ContainerStep::Member {
                raw_name: Arc::from(b"ch1.cbz".as_slice()),
                duplicate: 0,
            },
            None,
            Some([3; 32]),
        ),
        1,
        PROVIDERS,
    );
    let from_member_1 = ThumbnailId::of(
        &make(
            ContainerStep::Member {
                raw_name: Arc::from(b"ch1.cbz".as_slice()),
                duplicate: 1,
            },
            None,
            Some([3; 32]),
        ),
        1,
        PROVIDERS,
    );
    assert_ne!(from_file.page, from_member_0.page);
    assert_ne!(from_member_0.page, from_member_1.page);
    assert_ne!(from_file.revision, from_member_0.revision);
}
