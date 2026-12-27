//! Integration tests for nested books, ancestry budgets, zero-copy stored slices,
//! private quota-charged spools, provider-backed inner archives, and hostile fixtures.

use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use lt_core::{
    archive_budget::{BudgetLimit, NestedArchiveLimits},
    locator::{ContainerStep, DecodeMember, PageSelector, Resolution},
};
use lt_format_api::{
    AccessClass, ByteSource, DecodeRequest, Description, Entry, EntryKind, FormatProvider,
    FrameSink, Limit, ListPage, MediaClass, ProbeResult, ProviderError, ProviderInfo, Session,
};
use lt_format_host::{
    book::{
        Book, BookError, BookOptions, DecodeBudget, DecodeQuality, FolderOptions, FolderRecursion,
        PageOrdering, ZipOptions,
    },
    registry::{Executor, Registration, Registry},
};
use lt_png::PngProvider;
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};

const PNG_A: &[u8] =
    include_bytes!("../../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");
const PNG_B: &[u8] =
    include_bytes!("../../../../providers/lt-png/tests/fixtures/rgba-64-adam7.png");

fn deflated(name: &[u8]) -> MemberSpec<'_> {
    MemberSpec {
        storage: Storage::Deflated,
        ..MemberSpec::stored(name)
    }
}

fn stills() -> Registry {
    let mut registry = Registry::default();
    registry
        .register(Registration {
            provider: Box::new(PngProvider::default()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    registry
}

fn zip_archives(nested: NestedArchiveLimits) -> Registry {
    let mut registry = Registry::default();
    registry
        .register_zip(&ZipOptions {
            nested,
            ..ZipOptions::default()
        })
        .unwrap();
    registry
}

fn build_zip<'a>(entries: impl IntoIterator<Item = (MemberSpec<'a>, &'a [u8])>) -> Vec<u8> {
    let mut builder = ZipBuilder::new(Cursor::new(Vec::new()));
    for (spec, data) in entries {
        builder.add(spec, data).unwrap();
    }
    builder.finish(b"", Zip64::Auto).unwrap().into_inner()
}

/// Deterministic incompressible bytes (xorshift64*) so deflate ratio stays ~1x.
fn pseudo_random(len: usize, mut seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        let value = seed.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
        let take = value.len().min(len - out.len());
        out.extend_from_slice(&value[..take]);
    }
    out
}

/// Minimal mock archive container (`LTAR` magic, `.mar` extension) speaking `lt:format`
/// to exercise RAR/7z-style provider-backed inner and outer archives.
const MOCK_MAGIC: &[u8; 4] = b"LTAR";

fn build_mock_archive(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MOCK_MAGIC);
    out.extend_from_slice(&u32::try_from(entries.len()).unwrap().to_le_bytes());
    for (name, data) in entries {
        out.extend_from_slice(&u32::try_from(name.len()).unwrap().to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

struct MockArchiveProvider {
    info: ProviderInfo,
}

impl MockArchiveProvider {
    fn new() -> Self {
        Self {
            info: ProviderInfo {
                id: "org.leafturn.mock-arc".into(),
                version: "1.0.0".into(),
                media: vec![MediaClass::Archive],
                extensions: vec!["mar".into()],
            },
        }
    }
}

struct MockArchiveSession {
    entries: Vec<(Vec<u8>, Vec<u8>)>,
}

impl FormatProvider for MockArchiveProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        let score = if head.starts_with(MOCK_MAGIC) {
            100
        } else if name_hint.is_some_and(|n| n.to_ascii_lowercase().ends_with(".mar")) {
            20
        } else {
            return Ok(ProbeResult::NOT_MINE);
        };
        Ok(ProbeResult {
            score,
            media: MediaClass::Archive,
            access: AccessClass::Forward,
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let len = usize::try_from(source.len().ok_or(ProviderError::Truncated)?).unwrap();
        let mut raw = vec![0_u8; len];
        let mut pos = 0;
        while pos < len {
            let chunk = (len - pos).min(lt_format_api::MAX_READ_BYTES as usize);
            let n = source
                .read_at(pos as u64, &mut raw[pos..pos + chunk])
                .map_err(ProviderError::from)?;
            if n == 0 {
                return Err(ProviderError::Truncated);
            }
            pos += n;
        }
        if !raw.starts_with(MOCK_MAGIC) || raw.len() < 8 {
            return Err(ProviderError::Unsupported);
        }
        let count = u32::from_le_bytes(raw[4..8].try_into().unwrap()) as usize;
        let mut cursor = 8;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            if cursor + 4 > raw.len() {
                return Err(ProviderError::Truncated);
            }
            let nlen = u32::from_le_bytes(raw[cursor..cursor + 4].try_into().unwrap()) as usize;
            cursor += 4;
            if cursor + nlen + 4 > raw.len() {
                return Err(ProviderError::Truncated);
            }
            let name = raw[cursor..cursor + nlen].to_vec();
            cursor += nlen;
            let dlen = u32::from_le_bytes(raw[cursor..cursor + 4].try_into().unwrap()) as usize;
            cursor += 4;
            if cursor + dlen > raw.len() {
                return Err(ProviderError::Truncated);
            }
            let data = raw[cursor..cursor + dlen].to_vec();
            cursor += dlen;
            entries.push((name, data));
        }
        Ok(Box::new(MockArchiveSession { entries }))
    }
}

impl Session for MockArchiveSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        let start = usize::try_from(cursor).unwrap_or(self.entries.len());
        let end = start.saturating_add(limit as usize).min(self.entries.len());
        let entries = (start..end)
            .map(|i| Entry {
                token: i as u64,
                raw_name: self.entries[i].0.clone(),
                encoding_hint: Some("utf-8".into()),
                kind: EntryKind::File,
                size: Some(self.entries[i].1.len() as u64),
                packed_size: Some(self.entries[i].1.len() as u64),
                access: AccessClass::Forward,
            })
            .collect();
        Ok(ListPage {
            entries,
            next: (end < self.entries.len()).then_some(end as u64),
        })
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        let index = usize::try_from(token).unwrap_or(usize::MAX);
        let (_, data) = self
            .entries
            .get(index)
            .ok_or_else(|| ProviderError::OutputRejected("unknown mock member".into()))?;
        if data.len() > max_bytes as usize {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        Ok(data.clone())
    }
}

#[test]
fn nested_zip_indexes_spill_in_the_configured_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let spill = tmp.path().join("indexes");
    let path = tmp.path().join("outer.cbz");
    let inner = build_zip([(MemberSpec::stored(b"page.png"), PNG_A)]);
    let mut builder = ZipBuilder::new(Cursor::new(Vec::new()));
    builder
        .add(MemberSpec::stored(b"chapter.cbz"), &inner)
        .unwrap();
    for n in 0..30_000 {
        let name = format!("meta/{n:05}.txt");
        builder
            .add(MemberSpec::stored(name.as_bytes()), b"x")
            .unwrap();
    }
    fs::write(
        &path,
        builder.finish(b"", Zip64::Auto).unwrap().into_inner(),
    )
    .unwrap();
    let options = ZipOptions {
        index_budget: 1 << 20,
        spill_dir: spill.clone(),
        ..ZipOptions::default()
    };
    assert!(matches!(
        Book::open_zip(&path, stills(), &options),
        Err(BookError::Zip(lt_provider_zip::ZipError::Io(error)))
            if error.kind() == std::io::ErrorKind::NotFound
    ));
    fs::create_dir(&spill).unwrap();
    let mut book = Book::open_zip(&path, stills(), &options).unwrap();
    assert_eq!(book.name(0).as_deref(), Some("chapter.cbz/page.png"));
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    drop(book);
    assert!(fs::read_dir(&spill).unwrap().next().is_none());
}

struct HintedArchive {
    info: ProviderInfo,
    entries: Vec<Entry>,
}

impl FormatProvider for HintedArchive {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(&mut self, _: &[u8], name: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(if name == Some("book.epub") {
            ProbeResult {
                score: 100,
                media: MediaClass::Archive,
                access: AccessClass::Forward,
            }
        } else {
            ProbeResult::NOT_MINE
        })
    }

    fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        Ok(Box::new(ListingOnly(self.entries.clone())))
    }
}

struct ListingOnly(Vec<Entry>);

impl Session for ListingOnly {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn list(&mut self, _: u64, _: u32) -> Result<ListPage, ProviderError> {
        Ok(ListPage {
            entries: std::mem::take(&mut self.0),
            next: None,
        })
    }
}

#[test]
fn nested_provider_keeps_chapters_and_reads_through_its_zip_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("book.epub");
    let inner = build_zip([(MemberSpec::stored(b"leaf.png"), PNG_A)]);
    fs::write(
        &path,
        build_zip([
            (MemberSpec::stored(b"inner.cbz"), inner.as_slice()),
            (MemberSpec::stored(b"direct.png"), PNG_B),
        ]),
    )
    .unwrap();

    let entry = |token, name: &[u8], kind, hint: Option<&str>, size| Entry {
        token,
        raw_name: name.to_vec(),
        encoding_hint: hint.map(str::to_owned),
        kind,
        size,
        packed_size: None,
        access: AccessClass::Forward,
    };
    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    archives
        .register(Registration {
            provider: Box::new(HintedArchive {
                info: ProviderInfo {
                    id: "org.leafturn.test-hinted".into(),
                    version: "1.0.0".into(),
                    media: vec![MediaClass::Archive],
                    extensions: vec!["epub".into()],
                },
                entries: vec![
                    entry(
                        0,
                        b"inner.cbz",
                        EntryKind::File,
                        None,
                        Some(inner.len() as u64),
                    ),
                    entry(
                        1,
                        b"direct.png",
                        EntryKind::File,
                        None,
                        Some(PNG_B.len() as u64),
                    ),
                    entry(
                        2,
                        b"rtl",
                        EntryKind::Directory,
                        Some("lt:epub-direction"),
                        None,
                    ),
                    entry(
                        3,
                        b"Direct",
                        EntryKind::Directory,
                        Some("lt:epub-toc"),
                        Some(1),
                    ),
                ],
            }),
            executor: Executor::Wasm,
            priority: 0,
        })
        .unwrap();
    archives.pin("epub", "org.leafturn.test-hinted");
    let mut book = Book::open(&path, &mut archives, stills()).unwrap();
    assert_eq!(
        book.direction(),
        lt_core::book_setting::ReadOrder::RightToLeft
    );
    assert_eq!(book.chapters()[0].page_index, 1);
    assert_eq!(book.name(0).as_deref(), Some("inner.cbz/leaf.png"));
    assert_eq!(book.name(1).as_deref(), Some("direct.png"));
    assert_eq!(book.decode(1).unwrap().frame.shape.width, 64);
}

#[test]
fn folder_containing_archives_and_loose_images_opens_sorts_and_reconciles() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("series");
    fs::create_dir_all(root.join("bonus")).unwrap();
    fs::write(root.join("cover.png"), PNG_A).unwrap();

    let ch2 = build_zip([
        (MemberSpec::stored(b"p10.png"), PNG_B),
        (MemberSpec::stored(b"p2.png"), PNG_A),
    ]);
    let deep_inner = build_zip([(MemberSpec::stored(b"deep.png"), PNG_B)]);
    let ch10 = build_zip([(MemberSpec::stored(b"nested.zip"), deep_inner.as_slice())]);
    let bonus = build_zip([(deflated(b"ep1.png"), PNG_A)]);

    fs::write(root.join("ch 2.cbz"), &ch2).unwrap();
    fs::write(root.join("ch 10.cbz"), &ch10).unwrap();
    fs::write(root.join("bonus/extra.zip"), &bonus).unwrap();
    // A decoy text file with a .zip extension is skipped gracefully.
    fs::write(root.join("not-a-zip.zip"), b"plain text").unwrap();

    let folder_opts = FolderOptions {
        recursion: FolderRecursion::On,
        ..FolderOptions::default()
    };
    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    let mut book =
        Book::open_folder_with_archives(&root, &mut archives, stills(), &folder_opts).unwrap();
    assert_eq!(book.count(), 5);
    book.sort(PageOrdering::FileName);
    let names: Vec<String> = (0..book.count())
        .map(|i| book.name(i).unwrap().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "cover.png",
            "bonus/extra.zip/ep1.png",
            "ch 2.cbz/p2.png",
            "ch 2.cbz/p10.png",
            "ch 10.cbz/nested.zip/deep.png",
        ]
    );

    // Every page decodes to its expected dimensions.
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    assert_eq!(book.decode(1).unwrap().frame.shape.width, 41);
    assert_eq!(book.decode(2).unwrap().frame.shape.width, 41);
    assert_eq!(book.decode(3).unwrap().frame.shape.width, 64);
    assert_eq!(book.decode(4).unwrap().frame.shape.width, 64);

    // Check reader capabilities, serial/read_guard/validate, and descending sort.
    let reader = book.page_reader();
    let folder_decode = reader
        .page_decode(book.order().request(0).unwrap().handle())
        .unwrap();
    assert!(!folder_decode.serial());
    assert!(folder_decode.read_guard().is_none());
    folder_decode.validate().unwrap();
    let nested_decode = reader
        .page_decode(book.order().request(4).unwrap().handle())
        .unwrap();
    assert!(!nested_decode.serial());
    assert!(nested_decode.read_guard().is_none());
    nested_decode.validate().unwrap();

    book.sort(PageOrdering::FileNameDescending);
    assert_eq!(
        book.name(0).as_deref(),
        Some("ch 10.cbz/nested.zip/deep.png")
    );
    book.sort(PageOrdering::FileName);

    // Inspect multi-hop durable locator for ch 10.cbz/nested.zip/deep.png.
    assert!(book.select(4));
    let deep_handle = book.active().unwrap();
    let deep_locator = book.locator(deep_handle).unwrap();
    assert_eq!(
        deep_locator.occurrence.selector,
        PageSelector::Nested {
            containers: Arc::from([
                ContainerStep::File(PathBuf::from("ch 10.cbz")),
                ContainerStep::Member {
                    raw_name: Arc::from(b"nested.zip".as_slice()),
                    duplicate: 0,
                },
            ]),
            raw_name: Arc::from(b"deep.png".as_slice()),
            duplicate: 0,
        }
    );

    // Reopen unchanged -> Exact.
    let reopened =
        Book::open_folder_with_archives(&root, &mut archives, stills(), &folder_opts).unwrap();
    let resolved = reopened.resolve(&deep_locator);
    assert!(matches!(resolved, Resolution::Exact(_)), "{resolved:?}");

    // Add a sibling file (folder stamp changes, ch 10.cbz untouched) -> Recovered!
    fs::write(root.join("notes.txt"), b"hello").unwrap();
    let after_sibling =
        Book::open_folder_with_archives(&root, &mut archives, stills(), &folder_opts).unwrap();
    assert!(matches!(
        after_sibling.resolve(&deep_locator),
        Resolution::Recovered(_)
    ));

    // Modify ch 10.cbz on disk -> Changed, and detached PageDecode refuses stale archive with Changed.
    let stale_decode = book.page_decode(book.order().request(4).unwrap()).unwrap();
    let ch10_modified = build_zip([
        (MemberSpec::stored(b"nested.zip"), deep_inner.as_slice()),
        (MemberSpec::stored(b"extra.txt"), b"changed"),
    ]);
    fs::write(root.join("ch 10.cbz"), &ch10_modified).unwrap();
    assert!(matches!(stale_decode.validate(), Err(BookError::Changed)));
    assert!(matches!(
        stale_decode.decode(
            &mut stills(),
            DecodeQuality::Detail,
            DecodeBudget::default(),
            Arc::new(AtomicBool::new(false)),
        ),
        Err(BookError::Changed)
    ));
    let after_edit =
        Book::open_folder_with_archives(&root, &mut archives, stills(), &folder_opts).unwrap();
    assert_eq!(after_edit.resolve(&deep_locator), Resolution::Changed);

    // Remove ch 10.cbz -> Missing.
    fs::remove_file(root.join("ch 10.cbz")).unwrap();
    let after_remove =
        Book::open_folder_with_archives(&root, &mut archives, stills(), &folder_opts).unwrap();
    assert_eq!(after_remove.resolve(&deep_locator), Resolution::Missing);
}

#[test]
fn stored_inner_zips_use_zero_copy_slices_with_zero_spool_files() {
    let tmp = tempfile::tempdir().unwrap();
    let spool_root = tmp.path().join("spools");
    fs::create_dir(&spool_root).unwrap();

    let level2 = build_zip([
        (MemberSpec::stored(b"leaf1.png"), PNG_A),
        (deflated(b"leaf2.png"), PNG_B),
    ]);
    let level1 = build_zip([(MemberSpec::stored(b"level2.zip"), level2.as_slice())]);
    let outer = build_zip([
        (MemberSpec::stored(b"cover.png"), PNG_A),
        (MemberSpec::stored(b"level1.zip"), level1.as_slice()),
    ]);
    let path = tmp.path().join("stored-nested.cbz");
    fs::write(&path, &outer).unwrap();

    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    let options = BookOptions {
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    let mut book = Book::open_with_options(&path, &mut archives, stills(), &options).unwrap();
    assert!(book.spool_directory().is_none());
    assert_eq!(book.spool_file_count(), 0);
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);

    assert_eq!(book.count(), 3);
    assert_eq!(book.name(0).as_deref(), Some("cover.png"));
    assert_eq!(
        book.name(1).as_deref(),
        Some("level1.zip/level2.zip/leaf1.png")
    );
    assert_eq!(
        book.name(2).as_deref(),
        Some("level1.zip/level2.zip/leaf2.png")
    );
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    assert_eq!(book.decode(1).unwrap().frame.shape.width, 41);
    assert_eq!(book.decode(2).unwrap().frame.shape.width, 64);

    let req = book.order().request(2).unwrap();
    let decode = book.page_decode(req).unwrap();
    assert_eq!(
        decode.member(),
        Some(&DecodeMember::Nested(Arc::from([
            DecodeMember::ZipSlot(1),
            DecodeMember::ZipSlot(0),
            DecodeMember::ZipSlot(1),
        ])))
    );
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);
}

#[test]
fn deflated_inner_zip_uses_private_opaque_spool_and_cleans_up_on_drop() {
    let tmp = tempfile::tempdir().unwrap();
    let spool_root = tmp.path().join("spools");
    fs::create_dir(&spool_root).unwrap();

    let inner = build_zip([
        (MemberSpec::stored(b"p1.png"), PNG_A),
        (deflated(b"p2.png"), PNG_B),
    ]);
    let outer = build_zip([(deflated(b"chapter-secret-name.zip"), inner.as_slice())]);
    let path = tmp.path().join("compressed-nested.cbz");
    fs::write(&path, &outer).unwrap();

    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    let options = BookOptions {
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    let mut book = Book::open_with_options(&path, &mut archives, stills(), &options).unwrap();
    let spool_dir = book
        .spool_directory()
        .expect("deflated inner ZIP must create a private spool");
    assert!(spool_dir.starts_with(&spool_root));
    assert_eq!(book.spool_file_count(), 1);
    let entries: Vec<PathBuf> = fs::read_dir(&spool_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1);
    let spool_name = entries[0].file_name().unwrap().to_string_lossy();
    assert!(spool_name.starts_with("spool-") && spool_name.ends_with(".bin"));
    assert!(!spool_name.contains("chapter-secret-name"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&spool_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&entries[0]).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    assert_eq!(book.count(), 2);
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    assert_eq!(book.decode(1).unwrap().frame.shape.width, 64);

    // Detached PageDecode keeps the spool alive after Book drops, then cleans up when dropped.
    let detached = book.page_decode(book.order().request(1).unwrap()).unwrap();
    drop(book);
    assert!(spool_dir.exists());
    let decoded = detached
        .decode(
            &mut stills(),
            DecodeQuality::Detail,
            DecodeBudget::default(),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    assert_eq!(decoded.frame.shape.width, 64);
    drop(detached);
    assert!(!spool_dir.exists());
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);
}

#[test]
fn zip_to_archive_provider_and_provider_to_zip_work_through_registry() {
    let tmp = tempfile::tempdir().unwrap();
    let spool_root = tmp.path().join("spools");
    fs::create_dir(&spool_root).unwrap();

    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    archives
        .register(Registration {
            provider: Box::new(MockArchiveProvider::new()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();

    let inner_zip = build_zip([(MemberSpec::stored(b"deep.png"), PNG_B)]);
    let inner_mock = build_mock_archive(&[(b"01.png", PNG_A), (b"sub.zip", inner_zip.as_slice())]);

    // 1. ZIP (stored) -> mock provider (.mar) -> ZIP -> PNG:
    // outer ZIP -> .mar is zero-copy Window; .mar -> sub.zip spools via provider read_member.
    let outer_stored = build_zip([(MemberSpec::stored(b"ch1.mar"), inner_mock.as_slice())]);
    let stored_path = tmp.path().join("zip-to-mar-stored.cbz");
    fs::write(&stored_path, &outer_stored).unwrap();

    let options = BookOptions {
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    let mut book =
        Book::open_with_options(&stored_path, &mut archives, stills(), &options).unwrap();
    assert_eq!(book.count(), 2);
    assert_eq!(book.name(0).as_deref(), Some("ch1.mar/01.png"));
    assert_eq!(book.name(1).as_deref(), Some("ch1.mar/sub.zip/deep.png"));
    let mar_decode = book.page_decode(book.order().request(0).unwrap()).unwrap();
    assert!(mar_decode.serial());
    assert!(mar_decode.read_guard().is_none());
    mar_decode.validate().unwrap();
    drop(mar_decode);
    assert_eq!(book.decode(0).unwrap().frame.shape.width, 41);
    assert_eq!(book.decode(1).unwrap().frame.shape.width, 64);
    drop(book);
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);

    // Decoy `.mar` inside a ZIP is skipped cleanly; tight read budget hits ReadBytes via BudgetApiSource.
    let decoy_zip = build_zip([
        (
            MemberSpec::stored(b"decoy.mar"),
            b"not an ltar archive".as_slice(),
        ),
        (MemberSpec::stored(b"real.mar"), inner_mock.as_slice()),
    ]);
    let decoy_path = tmp.path().join("zip-decoy-mar.cbz");
    fs::write(&decoy_path, &decoy_zip).unwrap();
    let decoy_book =
        Book::open_with_options(&decoy_path, &mut archives, stills(), &options).unwrap();
    assert_eq!(decoy_book.count(), 2);
    drop(decoy_book);
    let tight_mar_read = BookOptions {
        nested: NestedArchiveLimits {
            max_read_bytes: 512,
            ..NestedArchiveLimits::DEFAULT
        },
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    assert!(matches!(
        Book::open_with_options(&stored_path, &mut archives, stills(), &tight_mar_read),
        Err(BookError::LimitExceeded(BudgetLimit::ReadBytes { .. }))
    ));

    // 2. Pure ZIP (stored) -> mock provider (.mar) with only images creates ZERO spool files.
    let leaf_mock = build_mock_archive(&[(b"page.png", PNG_A)]);
    let outer_pure = build_zip([(MemberSpec::stored(b"only.mar"), leaf_mock.as_slice())]);
    let pure_path = tmp.path().join("zip-to-mar-zero-spool.cbz");
    fs::write(&pure_path, &outer_pure).unwrap();
    let mut pure_book =
        Book::open_with_options(&pure_path, &mut archives, stills(), &options).unwrap();
    assert!(pure_book.spool_directory().is_none());
    assert_eq!(pure_book.spool_file_count(), 0);
    assert_eq!(pure_book.decode(0).unwrap().frame.shape.width, 41);
    drop(pure_book);

    // 3. Mock provider (.mar) -> ZIP -> PNG.
    let outer_mock = build_mock_archive(&[(b"inner.cbz", inner_zip.as_slice())]);
    let mock_path = tmp.path().join("mar-to-zip.mar");
    fs::write(&mock_path, &outer_mock).unwrap();
    let mut mock_book =
        Book::open_with_options(&mock_path, &mut archives, stills(), &options).unwrap();
    assert_eq!(mock_book.count(), 1);
    assert_eq!(mock_book.name(0).as_deref(), Some("inner.cbz/deep.png"));
    assert_eq!(mock_book.decode(0).unwrap().frame.shape.width, 64);
    let locator = mock_book
        .locator(mock_book.order().request(0).unwrap().handle())
        .unwrap();
    drop(mock_book);
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);

    // Reopen and reconcile locator cleanly.
    let reopened = Book::open_with_options(&mock_path, &mut archives, stills(), &options).unwrap();
    assert!(matches!(reopened.resolve(&locator), Resolution::Exact(_)));
}

#[test]
fn hostile_depth_exceeding_default_8_is_rejected_and_opt_in_raises_it() {
    let tmp = tempfile::tempdir().unwrap();
    let make_nested_zip = |levels: usize| {
        let mut current = build_zip([(MemberSpec::stored(b"leaf.png"), PNG_A)]);
        for level in (1..=levels).rev() {
            let name = format!("level-{level}.zip");
            current = build_zip([(MemberSpec::stored(name.as_bytes()), current.as_slice())]);
        }
        current
    };

    // Depth 8 (outer = 0, 8 nested levels inside) succeeds under defaults.
    let depth8_path = tmp.path().join("depth8.cbz");
    fs::write(&depth8_path, make_nested_zip(8)).unwrap();
    let mut book8 = Book::open_zip(&depth8_path, stills(), &ZipOptions::default()).unwrap();
    assert_eq!(book8.count(), 1);
    assert_eq!(book8.decode(0).unwrap().frame.shape.width, 41);

    // Depth 9 is rejected under defaults.
    let depth9_path = tmp.path().join("depth9.cbz");
    fs::write(&depth9_path, make_nested_zip(9)).unwrap();
    let err = Book::open_zip(&depth9_path, stills(), &ZipOptions::default())
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            BookError::LimitExceeded(BudgetLimit::Depth { depth: 9, limit: 8 })
        ),
        "{err:?}"
    );

    // Raising max_depth explicitly allows depth 9.
    let raised = ZipOptions {
        nested: NestedArchiveLimits {
            max_depth: 9,
            ..NestedArchiveLimits::DEFAULT
        },
        ..ZipOptions::default()
    };
    let mut book9 = Book::open_zip(&depth9_path, stills(), &raised).unwrap();
    assert_eq!(book9.count(), 1);
    assert_eq!(book9.decode(0).unwrap().frame.shape.width, 41);
}

#[test]
fn hostile_cumulative_entry_count_across_siblings_and_children_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let inner_a = build_zip([
        (MemberSpec::stored(b"a1.png"), PNG_A),
        (MemberSpec::stored(b"a2.png"), PNG_A),
        (MemberSpec::stored(b"a3.png"), PNG_A),
        (MemberSpec::stored(b"a4.png"), PNG_A),
        (MemberSpec::stored(b"a5.png"), PNG_A),
    ]);
    let inner_b = build_zip([
        (MemberSpec::stored(b"b1.png"), PNG_B),
        (MemberSpec::stored(b"b2.png"), PNG_B),
        (MemberSpec::stored(b"b3.png"), PNG_B),
        (MemberSpec::stored(b"b4.png"), PNG_B),
        (MemberSpec::stored(b"b5.png"), PNG_B),
    ]);
    let outer = build_zip([
        (MemberSpec::stored(b"a.zip"), inner_a.as_slice()),
        (MemberSpec::stored(b"b.zip"), inner_b.as_slice()),
    ]);
    let path = tmp.path().join("many-entries.cbz");
    fs::write(&path, &outer).unwrap();

    // Total entries = 2 (outer) + 5 (inner_a) + 5 (inner_b) = 12.
    // Limit 11 rejects when entering inner_b; limit 12 succeeds.
    let tight = ZipOptions {
        nested: NestedArchiveLimits {
            max_entries: 11,
            ..NestedArchiveLimits::DEFAULT
        },
        ..ZipOptions::default()
    };
    let err = Book::open_zip(&path, stills(), &tight).err().unwrap();
    assert!(
        matches!(
            err,
            BookError::LimitExceeded(BudgetLimit::Entries {
                count: 12,
                limit: 11
            })
        ),
        "{err:?}"
    );

    let exact = ZipOptions {
        nested: NestedArchiveLimits {
            max_entries: 12,
            ..NestedArchiveLimits::DEFAULT
        },
        ..ZipOptions::default()
    };
    let book = Book::open_zip(&path, stills(), &exact).unwrap();
    assert_eq!(book.count(), 10);
}

#[test]
fn hostile_zip_bombs_are_stopped_by_expansion_ratio_and_read_limits_without_leaking() {
    let tmp = tempfile::tempdir().unwrap();
    let spool_root = tmp.path().join("spools");
    fs::create_dir(&spool_root).unwrap();

    // 1. Single-level deflate bomb: 2 MiB of zeros inside a deflated member named bomb.zip.
    // Compresses to ~2 KiB -> ratio ~1000x > default 100x.
    let zeros = vec![0_u8; 2 << 20];
    let single_bomb = build_zip([(deflated(b"bomb.zip"), zeros.as_slice())]);
    let single_path = tmp.path().join("single-bomb.cbz");
    fs::write(&single_path, &single_bomb).unwrap();

    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    let options = BookOptions {
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    let err = Book::open_with_options(&single_path, &mut archives, stills(), &options)
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            BookError::LimitExceeded(BudgetLimit::ExpansionRatio { .. })
        ),
        "{err:?}"
    );
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);

    // 2. Recursive 42.zip-style bomb: inner ZIP stores 250 KiB of zeros uncompressed,
    // middle deflates 4 copies of it (~1 KiB total), and outer deflates middle (~1 KiB).
    // Extracting outer -> middle -> c1..c4 expands >1 MiB from ~1 KiB of physical input.
    let payload = vec![0_u8; 250 << 10];
    let inner = build_zip([
        (MemberSpec::stored(b"p.png"), PNG_A),
        (MemberSpec::stored(b"zero.bin"), payload.as_slice()),
    ]);
    let middle = build_zip([
        (deflated(b"c1.zip"), inner.as_slice()),
        (deflated(b"c2.zip"), inner.as_slice()),
        (deflated(b"c3.zip"), inner.as_slice()),
        (deflated(b"c4.zip"), inner.as_slice()),
    ]);
    let outer = build_zip([(deflated(b"mid.zip"), middle.as_slice())]);
    let recursive_path = tmp.path().join("recursive-bomb.cbz");
    fs::write(&recursive_path, &outer).unwrap();

    let tight_ratio = BookOptions {
        nested: NestedArchiveLimits {
            max_expansion_ratio: 20,
            ..NestedArchiveLimits::DEFAULT
        },
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    let err = Book::open_with_options(&recursive_path, &mut archives, stills(), &tight_ratio)
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            BookError::LimitExceeded(BudgetLimit::ExpansionRatio { .. })
        ),
        "{err:?}"
    );
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);

    // 3. Cumulative read-bytes limit stops reads cleanly.
    let inner_ok = build_zip([(MemberSpec::stored(b"p.png"), PNG_A)]);
    let outer_ok = build_zip([(MemberSpec::stored(b"ch.zip"), inner_ok.as_slice())]);
    let read_path = tmp.path().join("read-limited.cbz");
    fs::write(&read_path, &outer_ok).unwrap();
    let tight_read = BookOptions {
        nested: NestedArchiveLimits {
            max_read_bytes: 128,
            ..NestedArchiveLimits::DEFAULT
        },
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    let err = Book::open_with_options(&read_path, &mut archives, stills(), &tight_read)
        .err()
        .unwrap();
    assert!(
        matches!(err, BookError::LimitExceeded(BudgetLimit::ReadBytes { .. })),
        "{err:?}"
    );
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);
}

#[test]
fn hostile_spool_quota_breach_mid_stream_leaves_zero_leaked_files() {
    let tmp = tempfile::tempdir().unwrap();
    let spool_root = tmp.path().join("spools");
    fs::create_dir(&spool_root).unwrap();

    // Two incompressible inner ZIPs (~70 KiB each) under a 100 KiB cumulative spool quota:
    // the first spools cleanly (~70 KiB), and the second breaches quota mid-stream.
    let noise1 = pseudo_random(70 << 10, 0x1111_2222_3333_4444);
    let noise2 = pseudo_random(70 << 10, 0x5555_6666_7777_8888);
    let inner1 = build_zip([
        (MemberSpec::stored(b"p1.png"), PNG_A),
        (MemberSpec::stored(b"blob.bin"), noise1.as_slice()),
    ]);
    let inner2 = build_zip([
        (MemberSpec::stored(b"p2.png"), PNG_B),
        (MemberSpec::stored(b"blob.bin"), noise2.as_slice()),
    ]);
    let outer = build_zip([
        (deflated(b"part1.zip"), inner1.as_slice()),
        (deflated(b"part2.zip"), inner2.as_slice()),
    ]);
    let path = tmp.path().join("quota-breach.cbz");
    fs::write(&path, &outer).unwrap();

    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    let options = BookOptions {
        nested: NestedArchiveLimits {
            max_spool_bytes: 100 << 10,
            ..NestedArchiveLimits::DEFAULT
        },
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    let err = Book::open_with_options(&path, &mut archives, stills(), &options)
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            BookError::LimitExceeded(BudgetLimit::SpoolBytes { .. })
        ),
        "{err:?}"
    );
    // Both part1's completed spool file, part2's partial spool file, and the private
    // spool directory must all be completely removed.
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);
}

#[test]
fn hostile_member_names_never_escape_spool_and_keep_distinct_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let spool_root = tmp.path().join("spools");
    fs::create_dir(&spool_root).unwrap();

    let inner_a = build_zip([(MemberSpec::stored(b"page.png"), PNG_A)]);
    let inner_b = build_zip([(MemberSpec::stored(b"page.png"), PNG_B)]);
    let outer = build_zip([
        (deflated(b"../../escape.zip"), inner_a.as_slice()),
        (deflated(b"C:\\evil.zip"), inner_b.as_slice()),
        (deflated(b"bad\0name.zip"), inner_a.as_slice()),
        (deflated(b"dup/ch.zip"), inner_a.as_slice()),
        (deflated(b"dup/ch.zip"), inner_b.as_slice()),
    ]);
    let path = tmp.path().join("hostile-names.cbz");
    fs::write(&path, &outer).unwrap();

    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    let options = BookOptions {
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    let mut book = Book::open_with_options(&path, &mut archives, stills(), &options).unwrap();
    assert_eq!(book.count(), 5);
    assert_eq!(book.spool_file_count(), 5);

    let spool_dir = book.spool_directory().unwrap();
    assert!(spool_dir.starts_with(&spool_root));
    assert!(!tmp.path().join("escape.zip").exists());
    assert!(!spool_root.join("escape.zip").exists());
    for entry in fs::read_dir(&spool_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            name.starts_with("spool-") && name.ends_with(".bin"),
            "{name}"
        );
    }

    // Duplicate inner archives keep distinct durable locators and decode to their own images.
    let h_dup0 = book.order().request(3).unwrap().handle();
    let h_dup1 = book.order().request(4).unwrap().handle();
    let loc0 = book.locator(h_dup0).unwrap();
    let loc1 = book.locator(h_dup1).unwrap();
    assert_ne!(loc0.occurrence.selector, loc1.occurrence.selector);
    assert_eq!(book.resolve(&loc0), Resolution::Exact(h_dup0));
    assert_eq!(book.resolve(&loc1), Resolution::Exact(h_dup1));
    assert_eq!(book.decode(3).unwrap().frame.shape.width, 41);
    assert_eq!(book.decode(4).unwrap().frame.shape.width, 64);

    drop(book);
    assert!(!spool_dir.exists());
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);
}

#[test]
fn provider_archive_beyond_zip_preview_opens_after_listing_or_refresh() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("chapters.cbz");
    let chapter = build_mock_archive(&[(b"bonus.png", PNG_B)]);
    let names: Vec<_> = (0..105).map(|i| format!("p{i:03}.png")).collect();
    let write_book = |with_chapter| {
        let mut entries: Vec<_> = names
            .iter()
            .map(|name| (MemberSpec::stored(name.as_bytes()), PNG_A))
            .collect();
        if with_chapter {
            entries.push((MemberSpec::stored(b"chapter.mar"), chapter.as_slice()));
        }
        fs::write(&path, build_zip(entries)).unwrap();
    };
    let open_book = || {
        let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
        archives
            .register(Registration {
                provider: Box::new(MockArchiveProvider::new()),
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
        Book::open(&path, &mut archives, stills()).unwrap()
    };

    write_book(true);
    let mut book = open_book();
    assert_eq!(book.count(), 100);
    assert!(book.finish_listing().unwrap());
    assert_eq!(book.count(), 106);
    assert_eq!(book.name(105).as_deref(), Some("chapter.mar/bonus.png"));
    assert_eq!(book.decode(105).unwrap().frame.shape.width, 64);

    write_book(false);
    let mut book = open_book();
    write_book(true);
    book.refresh_zip().unwrap();
    assert_eq!(book.count(), 106);
    assert_eq!(book.name(105).as_deref(), Some("chapter.mar/bonus.png"));
}

#[test]
fn zip_with_nested_archive_past_preview_prefix_promotes_on_finish_listing() {
    let tmp = tempfile::tempdir().unwrap();
    let spool_root = tmp.path().join("spools");
    fs::create_dir(&spool_root).unwrap();

    // Place a deflated nested archive past the 100-entry preview prefix so promotion
    // must preserve the caller's custom `spool_root`.
    let inner = build_zip([(MemberSpec::stored(b"bonus.png"), PNG_B)]);
    let names: Vec<String> = (0..105).map(|i| format!("p{i:03}.png")).collect();
    let mut entries: Vec<(MemberSpec<'_>, &[u8])> = names
        .iter()
        .map(|name| (MemberSpec::stored(name.as_bytes()), PNG_A))
        .collect();
    entries.push((deflated(b"bonus.zip"), inner.as_slice()));
    let path = tmp.path().join("late-nested.cbz");
    fs::write(&path, build_zip(entries)).unwrap();

    let mut zip_reg = zip_archives(NestedArchiveLimits::DEFAULT);
    let custom_spool = BookOptions {
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };
    let mut book = Book::open_with_options(&path, &mut zip_reg, stills(), &custom_spool).unwrap();
    assert_eq!(book.count(), 100);
    assert!(book.spool_directory().is_none());
    assert!(book.select(42));
    let saved = book.locator(book.active().unwrap()).unwrap();
    assert!(book.finish_listing().unwrap());
    assert_eq!(book.count(), 106);
    let same_page = book.order().request(42).unwrap().handle();
    assert_eq!(book.name(42).as_deref(), Some("p042.png"));
    assert_eq!(
        (book.active(), book.resolve(&saved)),
        (Some(same_page), Resolution::Exact(same_page)),
    );
    let promoted_spool = book
        .spool_directory()
        .expect("promoted deflated inner archive uses custom spool_root");
    assert!(promoted_spool.starts_with(&spool_root));
    assert_eq!(book.spool_file_count(), 1);
    assert_eq!(book.name(105).as_deref(), Some("bonus.zip/bonus.png"));
    assert_eq!(book.decode(105).unwrap().frame.shape.width, 64);
    assert!(Path::new(&path).exists());
    drop(book);
    assert!(!promoted_spool.exists());
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);

    // Refreshing a flat ZIP rewritten on disk to contain a deflated nested ZIP promotes
    // cleanly and preserves `spool_root`.
    let refresh_path = tmp.path().join("refresh-nested.cbz");
    fs::write(
        &refresh_path,
        build_zip([(MemberSpec::stored(b"p1.png"), PNG_A)]),
    )
    .unwrap();
    let mut flat =
        Book::open_with_options(&refresh_path, &mut zip_reg, stills(), &custom_spool).unwrap();
    assert_eq!(flat.count(), 1);
    assert!(flat.spool_directory().is_none());
    assert_eq!(flat.spool_file_count(), 0);
    let inner_ref = build_zip([(MemberSpec::stored(b"p2.png"), PNG_B)]);
    fs::write(
        &refresh_path,
        build_zip([
            (MemberSpec::stored(b"p1.png"), PNG_A),
            (deflated(b"ch.zip"), inner_ref.as_slice()),
        ]),
    )
    .unwrap();
    flat.refresh_zip().unwrap();
    assert_eq!(flat.count(), 2);
    let refreshed_spool = flat
        .spool_directory()
        .expect("refreshed deflated inner archive uses custom spool_root");
    assert!(refreshed_spool.starts_with(&spool_root));
    assert_eq!(flat.name(1).as_deref(), Some("ch.zip/p2.png"));
    assert_eq!(flat.decode(1).unwrap().frame.shape.width, 64);
    drop(flat);
    assert!(!refreshed_spool.exists());
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);

    // Provider-backed outer archive enforces spool and expanded limits on inner archives.
    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    archives
        .register(Registration {
            provider: Box::new(MockArchiveProvider::new()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    let blob = pseudo_random(40 << 10, 7);
    let big_inner = build_zip([(MemberSpec::stored(b"blob.bin"), blob.as_slice())]);
    let outer_mar = build_mock_archive(&[(b"inner.zip", big_inner.as_slice())]);
    let mar_path = tmp.path().join("mar-quota.mar");
    fs::write(&mar_path, &outer_mar).unwrap();
    let spool_limited = BookOptions {
        nested: NestedArchiveLimits {
            max_spool_bytes: 8 << 10,
            ..NestedArchiveLimits::DEFAULT
        },
        ..BookOptions::default()
    };
    assert!(matches!(
        Book::open_with_options(&mar_path, &mut archives, stills(), &spool_limited),
        Err(BookError::LimitExceeded(BudgetLimit::SpoolBytes { .. }))
    ));
    let expanded_limited = BookOptions {
        nested: NestedArchiveLimits {
            max_expanded_bytes: 8 << 10,
            ..NestedArchiveLimits::DEFAULT
        },
        ..BookOptions::default()
    };
    assert!(matches!(
        Book::open_with_options(&mar_path, &mut archives, stills(), &expanded_limited),
        Err(BookError::LimitExceeded(BudgetLimit::ExpandedBytes { .. }))
    ));
}

#[test]
fn hostile_provider_forged_packed_size_and_declared_size_overruns_are_blocked() {
    #[derive(Clone, Copy)]
    enum HostileMode {
        ForgedPackedSizeBomb,
        DeclaredOneReturnsHugeIgnoringCap,
        DeclaredOneRefusesOverCap,
        LeafDeclaredOneIgnoringCap,
    }

    struct HostileProvider {
        info: ProviderInfo,
        mode: HostileMode,
    }

    struct HostileSession {
        mode: HostileMode,
    }

    impl HostileProvider {
        fn new(mode: HostileMode) -> Self {
            Self {
                info: ProviderInfo {
                    id: "org.leafturn.hostile-arc".into(),
                    version: "1.0.0".into(),
                    media: vec![MediaClass::Archive],
                    extensions: vec!["harc".into()],
                },
                mode,
            }
        }
    }

    impl FormatProvider for HostileProvider {
        fn info(&self) -> &ProviderInfo {
            &self.info
        }

        fn probe(
            &mut self,
            head: &[u8],
            name_hint: Option<&str>,
        ) -> Result<ProbeResult, ProviderError> {
            if head.starts_with(b"HARC")
                || name_hint.is_some_and(|n| n.to_ascii_lowercase().ends_with(".harc"))
            {
                Ok(ProbeResult {
                    score: 100,
                    media: MediaClass::Archive,
                    access: AccessClass::Forward,
                })
            } else {
                Ok(ProbeResult::NOT_MINE)
            }
        }

        fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            // Read the tiny 16-byte backing file so the host measures 16 real physical bytes.
            let mut buf = [0_u8; 64];
            let _ = source.read_at(0, &mut buf).map_err(ProviderError::from)?;
            Ok(Box::new(HostileSession { mode: self.mode }))
        }
    }

    impl Session for HostileSession {
        fn describe(&mut self) -> Result<Description, ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn decode(
            &mut self,
            _: &DecodeRequest,
            _: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn list(&mut self, cursor: u64, _: u32) -> Result<ListPage, ProviderError> {
            if cursor > 0 {
                return Ok(ListPage {
                    entries: Vec::new(),
                    next: None,
                });
            }
            let entries = match self.mode {
                HostileMode::ForgedPackedSizeBomb => vec![
                    Entry {
                        token: 0,
                        raw_name: b"bomb.zip".to_vec(),
                        encoding_hint: Some("utf-8".into()),
                        kind: EntryKind::File,
                        size: Some(256 << 10),
                        // Forged huge packed_size must NOT poison AncestryBudget::compressed_bytes.
                        packed_size: Some(1 << 62),
                        access: AccessClass::Forward,
                    },
                    Entry {
                        token: 1,
                        raw_name: b"sibling.zip".to_vec(),
                        encoding_hint: Some("utf-8".into()),
                        kind: EntryKind::File,
                        size: Some(256 << 10),
                        packed_size: Some(256 << 10),
                        access: AccessClass::Forward,
                    },
                ],
                HostileMode::DeclaredOneReturnsHugeIgnoringCap
                | HostileMode::DeclaredOneRefusesOverCap => vec![Entry {
                    token: 0,
                    raw_name: b"lie.zip".to_vec(),
                    encoding_hint: Some("utf-8".into()),
                    kind: EntryKind::File,
                    size: Some(1),
                    packed_size: Some(1),
                    access: AccessClass::Forward,
                }],
                HostileMode::LeafDeclaredOneIgnoringCap => vec![
                    Entry {
                        token: 0,
                        raw_name: b"empty.zip".to_vec(),
                        encoding_hint: Some("utf-8".into()),
                        kind: EntryKind::File,
                        size: Some(0),
                        packed_size: Some(0),
                        access: AccessClass::Forward,
                    },
                    Entry {
                        token: 1,
                        raw_name: b"page.png".to_vec(),
                        encoding_hint: Some("utf-8".into()),
                        kind: EntryKind::File,
                        size: Some(1),
                        packed_size: Some(1),
                        access: AccessClass::Forward,
                    },
                ],
            };
            Ok(ListPage {
                entries,
                next: None,
            })
        }

        fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
            match self.mode {
                HostileMode::ForgedPackedSizeBomb => Ok(vec![0_u8; 256 << 10]),
                HostileMode::DeclaredOneReturnsHugeIgnoringCap => {
                    assert_eq!(max_bytes, 1, "host must cap read_member to declared size 1");
                    Ok(vec![0xAA_u8; 16 << 10])
                }
                HostileMode::DeclaredOneRefusesOverCap => {
                    assert_eq!(max_bytes, 1, "host must cap read_member to declared size 1");
                    Err(ProviderError::LimitExceeded(Limit::OutputBytes))
                }
                HostileMode::LeafDeclaredOneIgnoringCap => {
                    if token == 0 {
                        Ok(Vec::new())
                    } else {
                        assert_eq!(max_bytes, 1, "host must cap page decode to declared size 1");
                        Ok(PNG_A.to_vec())
                    }
                }
            }
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let spool_root = tmp.path().join("spools");
    fs::create_dir(&spool_root).unwrap();
    let harc_bytes = b"HARC-tiny-header";
    let harc_path = tmp.path().join("hostile.harc");
    fs::write(&harc_path, harc_bytes).unwrap();
    let options = BookOptions {
        spool_root: Some(spool_root.clone()),
        ..BookOptions::default()
    };

    // 1. Outer hostile provider forging packed_size = 1 << 62 still trips ExpansionRatio.
    let mut archives = zip_archives(NestedArchiveLimits::DEFAULT);
    archives
        .register(Registration {
            provider: Box::new(HostileProvider::new(HostileMode::ForgedPackedSizeBomb)),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    let err = Book::open_with_options(&harc_path, &mut archives, stills(), &options)
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            BookError::LimitExceeded(BudgetLimit::ExpansionRatio { .. })
        ),
        "forged packed_size must still trip ExpansionRatio, got {err:?}"
    );
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);

    // 2. Same hostile provider nested inside a stored ZIP also trips ExpansionRatio.
    let outer_zip = build_zip([(MemberSpec::stored(b"evil.harc"), harc_bytes.as_slice())]);
    let outer_zip_path = tmp.path().join("zip-with-evil-harc.cbz");
    fs::write(&outer_zip_path, &outer_zip).unwrap();
    let err = Book::open_with_options(&outer_zip_path, &mut archives, stills(), &options)
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            BookError::LimitExceeded(BudgetLimit::ExpansionRatio { .. })
        ),
        "nested forged packed_size must still trip ExpansionRatio, got {err:?}"
    );
    assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);

    // 3. Member declaring uncompressed size = 1 is strictly capped on both overrun paths.
    for mode in [
        HostileMode::DeclaredOneReturnsHugeIgnoringCap,
        HostileMode::DeclaredOneRefusesOverCap,
    ] {
        let mut reg = zip_archives(NestedArchiveLimits::DEFAULT);
        reg.register(Registration {
            provider: Box::new(HostileProvider::new(mode)),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
        let err = Book::open_with_options(&harc_path, &mut reg, stills(), &options)
            .err()
            .unwrap();
        assert!(
            matches!(err, BookError::Provider(ProviderError::OutputRejected(_))),
            "declared-size overrun must be rejected, got {err:?}"
        );
        assert_eq!(fs::read_dir(&spool_root).unwrap().count(), 0);
    }

    // 4. Leaf page declaring uncompressed size = 1 is strictly capped on page decode.
    let mut leaf_reg = zip_archives(NestedArchiveLimits::DEFAULT);
    leaf_reg
        .register(Registration {
            provider: Box::new(HostileProvider::new(
                HostileMode::LeafDeclaredOneIgnoringCap,
            )),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    let mut book = Book::open_with_options(&harc_path, &mut leaf_reg, stills(), &options).unwrap();
    let err = book.decode(0).err().unwrap();
    assert!(
        matches!(err, BookError::Provider(ProviderError::OutputRejected(_))),
        "leaf declared-size overrun must be rejected, got {err:?}"
    );
}

#[test]
fn stored_inner_zip_with_local_encryption_bit_and_clear_central_bit_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let inner = build_zip([(MemberSpec::stored(b"page.png"), PNG_A)]);
    let mut outer = build_zip([(MemberSpec::stored(b"secret.zip"), inner.as_slice())]);
    // Set local general-purpose encryption bit 0 while leaving central directory bit 0 clear.
    let local_flags = u16::from_le_bytes([outer[6], outer[7]]) | 1;
    outer[6..8].copy_from_slice(&local_flags.to_le_bytes());

    let path = tmp.path().join("local-encrypted-inner.cbz");
    fs::write(&path, &outer).unwrap();
    let err = Book::open_zip(&path, stills(), &ZipOptions::default())
        .err()
        .unwrap();
    assert!(
        matches!(
            err,
            BookError::Zip(lt_provider_zip::ZipError::PasswordRequired)
        ),
        "local encryption flag must fail with PasswordRequired, got {err:?}"
    );
}
