use std::sync::{Arc, Mutex};

use lt_format_api::{
    AccessClass, AlphaMode, DecodeModes, FrameShape, FrameSink, Limit, OutlinePage, PixelFormat,
    ProbeResult, ProviderInfo,
};

use super::*;
use crate::source::MemorySource;

fn options() -> DocumentOptions {
    DocumentOptions::default()
}

#[test]
fn small_pages_are_raised_to_the_render_size_and_large_ones_left_alone() {
    let options = options();
    // A4 in points: fits 1920x1080, so it is enlarged to fit it, as NeeView does.
    assert_eq!(options.fixed_size((595, 842), None), (763, 1080));
    assert_eq!(options.fixed_size((842, 595), None), (1528, 1080));
    // Bigger than the render size on one side: unchanged.
    assert_eq!(options.fixed_size((2000, 1000), None), (2000, 1000));
    // A viewport-following request raises it the same way, never lowering it.
    assert_eq!(
        options.fixed_size((595, 842), Some((300, 400))),
        (810, 1080)
    );
    assert_eq!(
        options.fixed_size((595, 842), Some((1500, 2000))),
        (1500, 2000)
    );
    // Cut to the larger of the page's own size and the maximum size.
    assert_eq!(
        options.fixed_size((595, 842), Some((6000, 8000))),
        (3072, 4096)
    );
    assert_eq!(
        options.fixed_size((9000, 9000), Some((9000, 9000))),
        (9000, 9000)
    );
    // An empty request means the page's own size.
    assert_eq!(options.fixed_size((595, 842), Some((0, 0))), (763, 1080));
}

#[test]
fn settings_keep_neeviews_lower_bounds_and_edges_stay_under_the_ceiling() {
    let small = DocumentOptions::new((10, 10), (10, 10));
    assert_eq!(
        (small.render_size, small.maximum_size),
        ((256, 256), (1024, 1024))
    );
    let page = PageGeometry {
        width: 595,
        height: 842,
        max_edge: 900,
    };
    assert_eq!(
        options().edge(&page, None),
        900,
        "the ceiling wins over 1080"
    );
    let roomy = PageGeometry {
        max_edge: 32_768,
        ..page
    };
    assert_eq!(options().edge(&roomy, None), 1080);
    assert_eq!(options().edge(&roomy, Some((2000, 3000))), 3000);
}

/// A scripted document: page `n` is `(100 + n) x 200`, painted with its index.
struct Pages {
    count: u32,
    outline: Vec<OutlineEntry>,
    calls: Arc<Mutex<Vec<String>>>,
    lie: bool,
}

struct PagesProvider {
    info: ProviderInfo,
    pages: Option<Pages>,
}

impl PagesProvider {
    fn new(pages: Pages) -> Self {
        Self {
            info: ProviderInfo {
                id: "test.pages".into(),
                version: "1".into(),
                media: vec![MediaClass::Document],
                extensions: vec!["pdf".into()],
            },
            pages: Some(pages),
        }
    }
}

impl FormatProvider for PagesProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(if head.starts_with(b"%PDF-") {
            ProbeResult {
                score: 90,
                media: MediaClass::Document,
                access: AccessClass::Random,
            }
        } else {
            ProbeResult::NOT_MINE
        })
    }

    fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let pages = self.pages.take().ok_or(ProviderError::Unsupported)?;
        Ok(Box::new(PagesSession(pages)))
    }
}

struct PagesSession(Pages);

impl PagesSession {
    fn size(index: u32) -> (u32, u32) {
        (100 + index, 200)
    }

    fn paint(
        sink: &mut dyn FrameSink,
        width: u32,
        height: u32,
        value: u8,
    ) -> Result<(), ProviderError> {
        sink.reserve(FrameShape {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
        })?;
        sink.write_rows(0, &vec![value; (width * height * 4) as usize])?;
        sink.commit()
    }
}

impl Session for PagesSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        let (width, height) = Self::size(0);
        Ok(Description {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
            frames: Vec::new(),
            plays: lt_format_api::PlayCount::ONCE,
            page_count: self.0.count,
            orientation: 0,
            icc_profile: None,
            color: lt_format_api::ColorInfo::default(),
            modes: DecodeModes {
                full: true,
                scaled: true,
                region: true,
            },
            vector: false,
            peak_working_set: 0,
        })
    }

    fn page_geometry(&mut self, index: u32) -> Result<PageGeometry, ProviderError> {
        self.0
            .calls
            .lock()
            .unwrap()
            .push(format!("geometry {index}"));
        let (width, height) = Self::size(index);
        Ok(PageGeometry {
            width,
            height,
            max_edge: 4000,
        })
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let (width, height) = Self::size(request.index);
        let value = u8::try_from(request.index).unwrap();
        match request.target {
            DecodeTarget::Full => Self::paint(sink, width, height, value),
            // A page 100+n wide and 200 high, so half as wide as it is tall.
            DecodeTarget::Scaled(edge) if self.0.lie => {
                Self::paint(sink, 3000, edge.min(100), value)
            }
            DecodeTarget::Scaled(edge) => Self::paint(sink, edge / 2, edge, value),
            DecodeTarget::Region(region) => Self::paint(sink, region.width, region.height, value),
        }
    }

    fn decode_view(
        &mut self,
        view: &PageView,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        Self::paint(sink, view.window.width, view.window.height, 200)
    }

    fn outline(&mut self, cursor: u64, limit: u32) -> Result<OutlinePage, ProviderError> {
        let start = usize::try_from(cursor).unwrap().min(self.0.outline.len());
        let end = (start + limit as usize).min(self.0.outline.len());
        Ok(OutlinePage {
            entries: self.0.outline[start..end].to_vec(),
            next: (end < self.0.outline.len()).then_some(end as u64),
        })
    }
}

fn pages(count: u32, outline: Vec<OutlineEntry>) -> (Pages, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    (
        Pages {
            count,
            outline,
            calls: Arc::clone(&calls),
            lie: false,
        },
        calls,
    )
}

fn open_document(pages: Pages) -> Document {
    let mut provider = PagesProvider::new(pages);
    Document::open(
        &mut provider,
        Box::new(MemorySource(b"%PDF-1.7".to_vec().into())),
        options(),
    )
    .unwrap()
}

#[test]
fn pages_render_to_their_own_geometry_and_remember_it() {
    let (script, calls) = pages(3, Vec::new());
    let mut document = open_document(script);
    assert_eq!(document.page_count(), 3);
    let frame = document.render(2, PageTarget::Source).unwrap();
    assert_eq!((frame.shape.width, frame.shape.height), (102, 200));
    assert_eq!(frame.pixels[0], 2);
    document.render(2, PageTarget::Source).unwrap();
    assert_eq!(*calls.lock().unwrap(), ["geometry 2"]);
    let fit = document.render(1, PageTarget::Fit(1000)).unwrap();
    assert_eq!((fit.shape.width, fit.shape.height), (500, 1000));
    let crop = Region {
        x: 10,
        y: 20,
        width: 30,
        height: 40,
    };
    let region = document.render(0, PageTarget::Region(crop)).unwrap();
    assert_eq!((region.shape.width, region.shape.height), (30, 40));
    let view = document
        .render(
            0,
            PageTarget::View {
                edge: 2000,
                window: Region {
                    x: 0,
                    y: 0,
                    width: 50,
                    height: 20,
                },
            },
        )
        .unwrap();
    assert_eq!(
        (view.shape.width, view.shape.height, view.pixels[0]),
        (50, 20, 200)
    );
    let shown = document.render_for_display(0, Some((300, 600))).unwrap();
    assert_eq!(shown.shape.height, 1080, "raised to the render size");
}

#[test]
fn requests_outside_the_document_or_its_ceiling_are_rejected_before_the_provider() {
    let (script, calls) = pages(2, Vec::new());
    let mut document = open_document(script);
    assert!(matches!(
        document.render(2, PageTarget::Source),
        Err(ProviderError::OutputRejected(_))
    ));
    assert!(matches!(
        document.render(
            0,
            PageTarget::View {
                edge: 4001,
                window: Region {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1
                }
            }
        ),
        Err(ProviderError::OutputRejected(_))
    ));
    assert_eq!(*calls.lock().unwrap(), ["geometry 0"], "page 2 never asked");
}

#[test]
fn a_provider_that_ignores_its_page_size_is_caught_by_the_contract() {
    let (mut script, _) = pages(1, Vec::new());
    script.lie = true;
    let mut document = open_document(script);
    let result = document.render(0, PageTarget::Fit(5000));
    assert!(
        matches!(result, Err(ProviderError::OutputRejected(_))),
        "{result:?}"
    );
}

fn bookmark(title: &str, depth: u8, page: Option<u32>) -> OutlineEntry {
    OutlineEntry {
        title: title.into(),
        depth,
        page,
    }
}

#[test]
fn outlines_are_read_in_pages_and_checked_against_the_page_count() {
    let many: Vec<OutlineEntry> = (0..600)
        .map(|n| bookmark(&format!("b{n}"), 0, Some(n % 3)))
        .collect();
    let (script, _) = pages(3, many);
    let mut document = open_document(script);
    let outline = document.outline().unwrap();
    assert_eq!(outline.len(), 600);
    assert_eq!(outline[599].title, "b599");
    let (script, _) = pages(3, vec![bookmark("bad", 0, Some(3))]);
    assert!(matches!(
        open_document(script).outline(),
        Err(ProviderError::OutputRejected(_))
    ));
}

#[test]
fn a_hostile_outline_is_flattened_to_one_line_titles_and_connected_depths() {
    let outline = vec![
        bookmark("a\nb\u{7}c", 0, None),
        bookmark("jump", 32, None),
        bookmark("again", 32, None),
        bookmark("up", 0, None),
    ];
    let (script, _) = pages(1, outline);
    let found = open_document(script).outline().unwrap();
    let shape: Vec<(&str, u8)> = found.iter().map(|e| (e.title.as_str(), e.depth)).collect();
    assert_eq!(shape, [("a b c", 0), ("jump", 1), ("again", 2), ("up", 0)]);
}

#[test]
fn documents_open_as_books_with_labels_and_bookmarks_tied_to_pages() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sample.pdf");
    std::fs::write(&path, b"%PDF-1.7 not really").unwrap();
    let outline = vec![
        bookmark("Part", 0, Some(0)),
        bookmark("Chapter", 1, Some(2)),
        bookmark("Away", 1, None),
    ];
    let (script, _) = pages(3, outline);
    let mut documents = Registry::default();
    documents
        .register(crate::registry::Registration {
            provider: Box::new(PagesProvider::new(script)),
            executor: crate::registry::Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    let mut book = DocumentBook::open(&path, &mut documents, options()).unwrap();
    assert_eq!(book.provider(), "test.pages");
    assert_eq!(book.order().len(), 3);
    let listing = book.listing();
    let labels: Vec<String> = (0..3)
        .map(|index| {
            let request = book.order().request(index).unwrap();
            listing.label(request.handle()).unwrap().into_owned()
        })
        .collect();
    assert_eq!(labels, ["001.png", "002.png", "003.png"]);
    let titles: Vec<(&str, u8, Option<u32>)> = book
        .bookmarks()
        .iter()
        .map(|mark| {
            (
                mark.title.as_str(),
                mark.depth,
                mark.page.and_then(|h| book.page_index(h)),
            )
        })
        .collect();
    assert_eq!(
        titles,
        [
            ("Part", 0, Some(0)),
            ("Chapter", 1, Some(2)),
            ("Away", 1, None)
        ]
    );
    let frame = book.document().render(1, PageTarget::Source).unwrap();
    assert_eq!(frame.shape.width, 101);
    assert!(format!("{book:?}").contains("test.pages"));
    assert_eq!(page_name(998), "999.png");
    assert_eq!(page_name(u32::MAX), "4294967296.png");
}

#[test]
fn a_file_no_document_provider_claims_does_not_open() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("note.txt");
    std::fs::write(&path, b"hello").unwrap();
    let (script, _) = pages(1, Vec::new());
    let mut documents = Registry::default();
    documents
        .register(crate::registry::Registration {
            provider: Box::new(PagesProvider::new(script)),
            executor: crate::registry::Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    assert!(matches!(
        DocumentBook::open(&path, &mut documents, options()),
        Err(BookError::Open(_))
    ));
    assert!(matches!(
        DocumentBook::open(
            &directory.path().join("missing.pdf"),
            &mut documents,
            options()
        ),
        Err(BookError::File(_))
    ));
}

#[test]
fn a_provider_may_not_size_the_page_table_with_a_lie() {
    let (script, _) = pages(MAX_PAGES + 1, Vec::new());
    let mut provider = PagesProvider::new(script);
    let opened = Document::open(
        &mut provider,
        Box::new(MemorySource(b"%PDF-1.7".to_vec().into())),
        options(),
    );
    assert_eq!(
        opened.err(),
        Some(ProviderError::LimitExceeded(Limit::Entries))
    );
    let (script, _) = pages(MAX_PAGES, Vec::new());
    let mut provider = PagesProvider::new(script);
    assert!(
        Document::open(
            &mut provider,
            Box::new(MemorySource(b"%PDF-1.7".to_vec().into())),
            options(),
        )
        .is_ok()
    );
}

#[test]
fn sessions_without_pages_are_not_documents() {
    let (script, _) = pages(0, Vec::new());
    let mut provider = PagesProvider::new(script);
    let opened = Document::open(
        &mut provider,
        Box::new(MemorySource(b"%PDF-1.7".to_vec().into())),
        options(),
    );
    assert_eq!(opened.err(), Some(ProviderError::Unsupported));
    let _ = Limit::Deadline;
}

#[test]
fn document_book_exposes_listing_outline_and_resolves_page_locators() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("manual.pdf");
    std::fs::write(&path, b"%PDF-1.7\n").unwrap();
    let (script, _) = pages(
        4,
        vec![
            OutlineEntry {
                title: "Cover".into(),
                depth: 0,
                page: Some(0),
            },
            OutlineEntry {
                title: "Chapter 2".into(),
                depth: 1,
                page: Some(2),
            },
            OutlineEntry {
                title: "External".into(),
                depth: 1,
                page: None,
            },
        ],
    );
    let mut documents = Registry::default();
    documents
        .register(crate::registry::Registration {
            provider: Box::new(PagesProvider::new(script)),
            executor: crate::registry::Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    let book = DocumentBook::open(&path, &mut documents, options()).unwrap();
    assert_eq!(book.count(), 4);
    assert_eq!(book.name(2).as_deref(), Some("003.png"));
    assert_eq!(book.root().path, path.canonicalize().unwrap());

    let listing = book.listing();
    assert_eq!(listing.outline().len(), 3);
    assert_eq!(listing.outline()[1].title, "Chapter 2");
    assert_eq!(listing.outline()[1].depth, 1);
    assert_eq!(
        listing.outline()[1].page.and_then(|h| book.page_index(h)),
        Some(2)
    );
    assert_eq!(listing.outline()[2].page, None);

    let handle2 = book.order().request(2).unwrap().handle();
    assert_eq!(book.label(handle2).as_deref(), Some("003.png"));
    let loc2 = book.locator(handle2).unwrap();
    assert_eq!(book.resolve(&loc2), Resolution::Exact(handle2));

    let dup_loc = PageLocator {
        root: book.root().clone(),
        occurrence: OccurrenceLocator {
            selector: PageSelector::Member {
                raw_name: Arc::from(b"003.png".as_slice()),
                duplicate: 1,
            },
            evidence: PageEvidence::Member {
                size: None,
                digest: None,
            },
        },
    };
    assert_eq!(book.resolve(&dup_loc), Resolution::Changed);

    let missing_loc = PageLocator {
        root: book.root().clone(),
        occurrence: OccurrenceLocator {
            selector: PageSelector::Member {
                raw_name: Arc::from(b"999.png".as_slice()),
                duplicate: 0,
            },
            evidence: PageEvidence::Member {
                size: None,
                digest: None,
            },
        },
    };
    assert_eq!(book.resolve(&missing_loc), Resolution::Missing);

    let loose_loc = PageLocator {
        root: book.root().clone(),
        occurrence: OccurrenceLocator {
            selector: PageSelector::Loose,
            evidence: PageEvidence::Member {
                size: None,
                digest: None,
            },
        },
    };
    assert_eq!(book.resolve(&loose_loc), Resolution::Missing);

    let (mut doc, meta) = book.split();
    assert_eq!(doc.page_count(), 4);
    assert_eq!(meta.count(), 4);
    assert_eq!(meta.bookmarks().len(), 3);
    assert_eq!(meta.resolve(&loc2), Resolution::Exact(handle2));
    assert!(doc.render(0, PageTarget::Source).is_ok());
}
