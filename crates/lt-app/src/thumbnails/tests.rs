use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use lt_catalog::thumbnails::ThumbnailId;
use lt_core::page_order::PageHandle;
use lt_format_host::still::StillPolicy;
use lt_raster::{image::Bgra8Image, thumbnail::ThumbnailPolicy};
use lt_sched::{still::Limits, thumbnail::ThumbnailBudget};
use lt_ui::reader::{DecodeFailure, Quality, ThumbnailSource as _};

use super::{BookThumbnails, open_cache};
use crate::{OpenOptions, open, still_version, stills};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/kill-test")
        .join(name)
}

fn run(source: &BookThumbnails, page: PageHandle) -> Result<Bgra8Image, DecodeFailure> {
    let job = source
        .job(page, ThumbnailPolicy::default(), None)
        .expect("the page is in the listing");
    (job.work.data)(Arc::new(AtomicBool::new(false)))
}

#[test]
fn book_thumbnails_are_private_cached_and_keyed_by_occurrence() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("book.cbz");
    std::fs::copy(fixture("sample.cbz"), &path).unwrap();
    let policy = StillPolicy::default();
    let book = open(&path, &OpenOptions::default(), stills(policy.clone())).unwrap();
    let cache = open_cache(&temp.path().join("profile/thumbnails"), Limits::default()).unwrap();
    assert_eq!(cache.cap(), ThumbnailBudget::default().disk);
    assert_eq!(
        open_cache(&temp.path().join("low"), Limits::low_memory())
            .unwrap()
            .cap(),
        ThumbnailBudget::low_memory().disk
    );
    let source = BookThumbnails {
        reader: book.page_reader(),
        policy,
        provider: still_version(&StillPolicy::default()),
        cache: Some(Arc::clone(&cache)),
    };
    let pages: Vec<_> = (0..book.count())
        .map(|index| book.order().request(index).unwrap().handle())
        .collect();
    // The sample repeats "page 10.png": each occurrence has its own key.
    let keys: HashSet<_> = pages
        .iter()
        .map(|&page| {
            let job = source.job(page, ThumbnailPolicy::default(), None).unwrap();
            assert_eq!(job.key.page.quality, Quality::Preview);
            assert_eq!(job.key.generation, ThumbnailPolicy::default().generation());
            assert!(job.work.bytes.output >= ThumbnailPolicy::default().max_output_bytes());
            job.key
        })
        .collect();
    assert_eq!(keys.len(), pages.len());

    for &page in &pages {
        let image = run(&source, page).unwrap();
        assert!(image.width().max(image.height()) <= ThumbnailPolicy::default().long_edge());
        assert!(image.width() > 0 && image.height() > 0);
    }
    assert_eq!(cache.stats().unwrap().entries, pages.len() as u64);

    // A kept thumbnail is served before the page is read again.
    let locator = book.locator(pages[0]).unwrap();
    let id = ThumbnailId::of(&locator, ThumbnailPolicy::default().generation());
    let kept = lt_raster::thumbnail::render(
        &Bgra8Image::from_raw(3, 2, vec![0x40; 3 * 2 * 4]),
        ThumbnailPolicy::default(),
    )
    .unwrap();
    assert!(cache.put(&id, &kept.jpeg).unwrap());
    let served = run(&source, pages[0]).unwrap();
    assert_eq!((served.width(), served.height()), (3, 2));

    // A handle from another listing generation is refused.
    let other = open(
        &path,
        &OpenOptions::default(),
        stills(StillPolicy::default()),
    )
    .unwrap();
    let foreign = other.order().request(0).unwrap().handle();
    assert!(
        source
            .job(foreign, ThumbnailPolicy::default(), None)
            .is_err()
    );

    // Without a cache, thumbnails are still made.
    let uncached = BookThumbnails {
        cache: None,
        ..source
    };
    assert!(run(&uncached, pages[1]).is_ok());
}
