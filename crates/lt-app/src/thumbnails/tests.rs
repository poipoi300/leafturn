use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use lt_catalog::thumbnails::ThumbnailId;
use lt_core::page_order::PageHandle;
use lt_format_host::{
    book::BookError,
    registry::{Executor, Registration, Registry},
    still::StillPolicy,
};
use lt_raster::{image::Bgra8Image, thumbnail::ThumbnailPolicy};
use lt_sched::{still::Limits, thumbnail::ThumbnailBudget};
use lt_ui::reader::{DecodeCredit, DecodeFailure, Quality, ThumbnailSource as _};

use super::{BookThumbnails, Reserved, open_cache};
use crate::{
    MIB, OpenOptions, StillProviders, open, still_version, still_version_of, still_version_with,
    stills, stills_with,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/kill-test")
        .join(name)
}

fn run(source: &BookThumbnails, page: PageHandle) -> Result<Bgra8Image, DecodeFailure> {
    let job = source
        .job(page, ThumbnailPolicy::default(), None, Limits::default())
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
        providers: StillProviders::builtin(true),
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
            let job = source
                .job(page, ThumbnailPolicy::default(), None, Limits::default())
                .unwrap();
            assert_eq!(job.key.page.quality, Quality::Preview);
            assert_eq!(job.key.generation, ThumbnailPolicy::default().generation());
            assert!(job.work.bytes.output >= ThumbnailPolicy::default().max_output_bytes());
            job.key
        })
        .collect();
    assert_eq!(keys.len(), pages.len());

    // A first attempt fits background work under either memory profile, and
    // a retry reserves the scratch total its credit names, so a shortfall it
    // reports is always more than it held.
    for limits in [Limits::default(), Limits::low_memory()] {
        let job = source
            .job(pages[0], ThumbnailPolicy::default(), None, limits)
            .unwrap();
        assert!(
            job.work.bytes.total().unwrap() <= limits.prefetch,
            "{limits:?}"
        );
        let more = DecodeCredit {
            input: job.work.bytes.input * 2,
            scratch: Some(job.work.bytes.scratch + MIB),
        };
        let retry = source
            .job(pages[0], ThumbnailPolicy::default(), Some(more), limits)
            .unwrap();
        assert_eq!(retry.work.bytes.input, more.input);
        assert_eq!(Some(retry.work.bytes.scratch), more.scratch);
        assert_eq!(retry.key, job.key);

        // A page that needs more input before any scratch was learned is
        // fitted again; under low memory the first attempt's guess would not
        // fit beside it.
        let input = DecodeCredit {
            input: job.work.bytes.input + 16 * MIB,
            scratch: None,
        };
        let guess = input.input + job.work.bytes.scratch + job.work.bytes.output;
        assert_eq!(guess > limits.prefetch, limits == Limits::low_memory());
        let retry = source
            .job(pages[0], ThumbnailPolicy::default(), Some(input), limits)
            .unwrap();
        assert_eq!(retry.work.bytes.input, input.input);
        assert!(
            retry.work.bytes.total().unwrap() <= limits.prefetch,
            "{limits:?}"
        );
    }

    for &page in &pages {
        let image = run(&source, page).unwrap();
        assert!(image.width().max(image.height()) <= ThumbnailPolicy::default().long_edge());
        assert!(image.width() > 0 && image.height() > 0);
    }
    assert_eq!(cache.stats().unwrap().entries, pages.len() as u64);

    // A kept thumbnail is served before the page is read again.
    let locator = book.locator(pages[0]).unwrap();
    let id = ThumbnailId::of(
        &locator,
        ThumbnailPolicy::default().generation(),
        &still_version(&StillPolicy::default()),
    );
    let kept = lt_raster::thumbnail::render(
        &Bgra8Image::from_raw(3, 2, vec![0x40; 3 * 2 * 4]),
        ThumbnailPolicy::default(),
    )
    .unwrap();
    assert!(cache.put(&id, &kept.jpeg).unwrap());
    let served = run(&source, pages[0]).unwrap();
    assert_eq!((served.width(), served.height()), (3, 2));
    // A kept thumbnail that no longer decodes is made again and replaced.
    assert!(cache.put(&id, b"not a jpeg").unwrap());
    let remade = run(&source, pages[0]).unwrap();
    assert!(remade.width() > 3);
    assert!(lt_raster::thumbnail::Thumbnail::from_jpeg(cache.get(&id).unwrap().unwrap()).is_ok());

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
            .job(foreign, ThumbnailPolicy::default(), None, Limits::default())
            .is_err()
    );

    // Without a cache, thumbnails are still made.
    let uncached = BookThumbnails {
        cache: None,
        ..source
    };
    assert!(run(&uncached, pages[1]).is_ok());
}

#[test]
fn disabling_svg_also_disables_its_cached_thumbnail() {
    use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("book.cbz");
    let mut zip = ZipBuilder::new(std::fs::File::create(&path).unwrap());
    // The name passes the still-image listing with SVG off. Only the SVG
    // provider can decode the contents.
    zip.add(
        MemberSpec::stored(b"page.png"),
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
             <rect width="8" height="8" fill="#ff0000"/></svg>"##,
    )
    .unwrap();
    zip.finish(b"", Zip64::Auto).unwrap();
    let policy = StillPolicy::default();
    let book = open(&path, &OpenOptions::default(), stills(policy.clone())).unwrap();
    let source = BookThumbnails {
        reader: book.page_reader(),
        provider: still_version(&policy),
        policy,
        providers: StillProviders::builtin(true),
        cache: open_cache(&temp.path().join("cache"), Limits::default()),
    };
    let page = book.order().request(0).unwrap().handle();
    let Err(DecodeFailure::Credit { bytes, .. }) = run(&source, page) else {
        panic!("the first thumbnail request should ask for SVG input credit");
    };
    let admitted = source
        .job(
            page,
            ThumbnailPolicy::default(),
            Some(bytes),
            Limits::default(),
        )
        .unwrap();
    (admitted.work.data)(Arc::new(AtomicBool::new(false))).unwrap();
    assert_eq!(source.cache.as_ref().unwrap().stats().unwrap().entries, 1);
    let disabled = BookThumbnails {
        providers: StillProviders::builtin(false),
        ..source
    };
    assert!(matches!(run(&disabled, page), Err(DecodeFailure::Page(_))));
}

#[test]
fn a_shortfall_carries_only_what_the_page_asked_for() {
    let credit = |failure| match failure {
        DecodeFailure::Credit { bytes, .. } => bytes,
        other => panic!("expected a credit, got {other:?}"),
    };
    let guessed = Reserved {
        learned: DecodeCredit {
            input: MIB,
            scratch: None,
        },
        total: 20 * MIB,
        workspace: 10 * MIB,
    };
    assert_eq!(
        credit(guessed.shortfall(BookError::InputRequired(3 * MIB))),
        DecodeCredit {
            input: 3 * MIB,
            scratch: None,
        }
    );
    // The scratch total grows by what the decoder lacked.
    assert_eq!(
        credit(guessed.shortfall(BookError::ScratchRequired(12 * MIB))),
        DecodeCredit {
            input: MIB,
            scratch: Some(22 * MIB),
        }
    );
    let learned = Reserved {
        learned: DecodeCredit {
            input: MIB,
            scratch: Some(20 * MIB),
        },
        ..guessed
    };
    assert_eq!(
        credit(learned.shortfall(BookError::InputRequired(3 * MIB))),
        DecodeCredit {
            input: 3 * MIB,
            scratch: Some(20 * MIB),
        }
    );
    assert!(matches!(
        guessed.shortfall(BookError::Changed),
        DecodeFailure::Page(_)
    ));
}

#[test]
fn a_16_bit_png_has_a_thumbnail() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("page.png");
    crate::tests::deep_png(&path, 2048, 1536);
    let policy = StillPolicy::default();
    let book = open(&path, &OpenOptions::default(), stills(policy.clone())).unwrap();
    let source = BookThumbnails {
        reader: book.page_reader(),
        policy,
        providers: StillProviders::builtin(true),
        provider: still_version(&StillPolicy::default()),
        cache: None,
    };
    let page = book.order().request(0).unwrap().handle();
    let thumbnail = run(&source, page).unwrap();
    // 0x00ff of 0xffff rounds to 1 of 255.
    assert_eq!(&thumbnail.as_bytes()[..4], &[1, 1, 1, 255]);
}

/// Reports `info` and recognises nothing: a provider a cache key can name.
struct Reports(lt_format_api::ProviderInfo);

impl lt_format_api::FormatProvider for Reports {
    fn info(&self) -> &lt_format_api::ProviderInfo {
        &self.0
    }

    fn probe(
        &mut self,
        _: &[u8],
        _: Option<&str>,
    ) -> Result<lt_format_api::ProbeResult, lt_format_api::ProviderError> {
        Ok(lt_format_api::ProbeResult::NOT_MINE)
    }

    fn open(
        &mut self,
        _: Box<dyn lt_format_api::ByteSource>,
    ) -> Result<Box<dyn lt_format_api::Session>, lt_format_api::ProviderError> {
        Err(lt_format_api::ProviderError::Unsupported)
    }
}

/// `stills` with one more provider, reporting `id` at `version`.
fn with_provider(mut stills: Registry, id: &str, version: &str) -> Registry {
    stills
        .register(Registration {
            provider: Box::new(Reports(lt_format_api::ProviderInfo {
                id: id.into(),
                version: version.into(),
                media: vec![lt_format_api::MediaClass::Still],
                extensions: Vec::new(),
            })),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    stills
}

/// The first page of a copy of the sample book, thumbnailed into one cache.
struct KeptPage {
    _temp: tempfile::TempDir,
    book: lt_format_host::book::Book,
    cache: Arc<lt_catalog::thumbnails::ThumbnailCache>,
}

impl KeptPage {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("book.cbz");
        std::fs::copy(fixture("sample.cbz"), &path).unwrap();
        let book = open(
            &path,
            &OpenOptions::default(),
            stills(StillPolicy::default()),
        )
        .unwrap();
        let cache = open_cache(&temp.path().join("thumbnails"), Limits::default()).unwrap();
        Self {
            _temp: temp,
            book,
            cache,
        }
    }

    /// The page's thumbnail when its decodes are cached under `version`. A
    /// cancelled job cannot make a thumbnail, so it succeeds only by
    /// recalling a kept one.
    fn thumbnail(&self, version: &Arc<str>, cancelled: bool) -> Result<u32, String> {
        let source = BookThumbnails {
            reader: self.book.page_reader(),
            policy: StillPolicy::default(),
            providers: StillProviders::builtin(true),
            provider: Arc::clone(version),
            cache: Some(Arc::clone(&self.cache)),
        };
        let page = self.book.order().request(0).unwrap().handle();
        let job = source
            .job(page, ThumbnailPolicy::default(), None, Limits::default())
            .unwrap();
        (job.work.data)(Arc::new(AtomicBool::new(cancelled)))
            .map(|image| image.width())
            .map_err(|failure| format!("{failure:?}"))
    }

    /// Whether a thumbnail made under `before` is served under `after`.
    fn served_across(&self, before: &Arc<str>, after: &Arc<str>) -> bool {
        self.thumbnail(before, false).unwrap();
        self.thumbnail(before, true)
            .expect("the kept thumbnail is served under its own version");
        self.thumbnail(after, true).is_ok()
    }
}

/// A registry of the built-in decoders alone, as fakes, whatever workers this
/// machine has.
fn built_ins() -> Registry {
    with_provider(
        with_provider(
            Registry::default(),
            lt_png::PngProvider::ID,
            lt_png::PngProvider::VERSION,
        ),
        lt_image::ImageProvider::ID,
        lt_image::ImageProvider::VERSION,
    )
}

#[test]
fn a_kept_thumbnail_is_made_again_after_a_built_in_provider_version_changes() {
    let page = KeptPage::new();
    let version = |png| {
        still_version_of(
            &with_provider(Registry::default(), lt_png::PngProvider::ID, png),
            "",
        )
    };
    let (released, fixed) = (version("0.1.0+r1"), version("0.1.0+r2"));
    assert!(
        !page.served_across(&released, &fixed),
        "a thumbnail the earlier decoder made was served"
    );
    let made = page.thumbnail(&fixed, false).unwrap();
    assert_eq!(page.thumbnail(&fixed, true), Ok(made));
    // The fixed decoder's thumbnail replaced the earlier one.
    assert_eq!(page.cache.stats().unwrap().entries, 1);
}

#[test]
fn a_kept_thumbnail_is_made_again_when_a_page_worker_comes_or_goes() {
    let page = KeptPage::new();
    for worker in [
        lt_format_host::scene::SCENE_PROVIDER_ID,
        "org.leafturn.media.ffmpeg",
    ] {
        let without = still_version_of(&built_ins(), "");
        let with = still_version_of(&with_provider(built_ins(), worker, "0.1.0+r1"), "");
        assert!(
            !page.served_across(&without, &with),
            "a thumbnail made before {worker} started was served"
        );
        assert!(
            !page.served_across(&with, &without),
            "a thumbnail {worker} may have made was served after it left"
        );
    }
}

#[test]
fn the_still_version_names_every_registered_still_provider() {
    for svg in [true, false] {
        let providers = StillProviders::builtin(svg);
        let policy = StillPolicy::default();
        let version = still_version_with(&policy, &providers);
        for info in stills_with(policy, &providers).providers() {
            assert!(
                version.contains(&format!("{:?}@{:?};", info.id, info.version)),
                "{} is missing from {version}",
                info.id
            );
        }
        // Each built-in names itself by the version it reports.
        for (id, reported) in [
            (lt_png::PngProvider::ID, lt_png::PngProvider::VERSION),
            (
                lt_image::ImageProvider::ID,
                lt_image::ImageProvider::VERSION,
            ),
        ] {
            assert!(
                version.contains(&format!("{id:?}@{reported:?};")),
                "{version}"
            );
        }
        let svg_named = format!(
            "{:?}@{:?};",
            lt_image::SvgProvider::ID,
            lt_image::SvgProvider::VERSION
        );
        assert_eq!(version.contains(&svg_named), svg, "{version}");
    }
}
