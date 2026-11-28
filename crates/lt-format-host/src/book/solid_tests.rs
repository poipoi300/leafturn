//! Solid and forward-only members are spooled once, evicted by use under a
//! strict quota, and never outlive the book.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool},
};

use lt_core::archive_budget::NestedArchiveLimits;
use lt_format_api::{
    AccessClass, ByteSource, DecodeRequest, Description, Entry, EntryKind, FormatProvider,
    FrameSink, Limit, ListPage, MediaClass, ProbeResult, ProviderError, ProviderInfo, Session,
};

use super::*;
use crate::registry::{Executor, Registration};

/// Reads of each member, by archive generation and token.
type Reads = Arc<Mutex<HashMap<(usize, u64), u32>>>;

fn jpeg(shade: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode(&[shade], 1, 1, image::ExtendedColorType::L8)
        .unwrap();
    bytes
}

/// Equal-sized pages with distinct pixels.
fn pages(count: u8) -> Vec<Vec<u8>> {
    padded_pages(count, 0)
}

fn padded_pages(count: u8, at_least: usize) -> Vec<Vec<u8>> {
    let mut pages: Vec<_> = (0..count).map(|n| jpeg(n * 20 + 10)).collect();
    let len = pages.iter().map(Vec::len).max().unwrap().max(at_least);
    for page in &mut pages {
        // Padding after the end of image marker is ignored by decoders.
        page.resize(len, 0);
    }
    pages
}

struct Members {
    pages: Vec<Vec<u8>>,
    access: AccessClass,
}

/// Two barriers the next member read waits on: it signals it is reading,
/// then waits to be let go.
type Gate = Arc<Mutex<Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>>>;
type Listing = Vec<(String, Vec<u8>, AccessClass)>;
type Serve = Box<dyn FnMut(usize, &[u8]) -> Listing + Send>;

/// An archive provider whose opens serve `serve(open index, head)`.
struct MockProvider {
    info: ProviderInfo,
    opens: usize,
    serve: Serve,
    reads: Reads,
    gate: Gate,
}

struct MockSession {
    generation: usize,
    members: Listing,
    reads: Reads,
    gate: Gate,
}

impl FormatProvider for MockProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(ProbeResult {
            score: 100,
            media: MediaClass::Archive,
            access: AccessClass::Forward,
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let mut head = vec![0; 16];
        let read = source.read_at(0, &mut head).map_err(ProviderError::from)?;
        head.truncate(read);
        let generation = self.opens;
        self.opens += 1;
        let members = (self.serve)(generation, &head);
        Ok(Box::new(MockSession {
            generation,
            members,
            reads: Arc::clone(&self.reads),
            gate: Arc::clone(&self.gate),
        }))
    }
}

impl Session for MockSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn list(&mut self, cursor: u64, _: u32) -> Result<ListPage, ProviderError> {
        assert_eq!(cursor, 0);
        Ok(ListPage {
            entries: self
                .members
                .iter()
                .enumerate()
                .map(|(token, (name, data, access))| Entry {
                    token: token as u64,
                    raw_name: name.clone().into_bytes(),
                    encoding_hint: None,
                    kind: EntryKind::File,
                    // A member named like a liar declares half its size.
                    size: Some(if name.contains("liar") {
                        data.len() as u64 / 2
                    } else {
                        data.len() as u64
                    }),
                    packed_size: None,
                    access: *access,
                })
                .collect(),
            next: None,
        })
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        let gate = self.gate.lock().unwrap().take();
        if let Some((entered, proceed)) = gate {
            entered.wait();
            proceed.wait();
        }
        *self
            .reads
            .lock()
            .unwrap()
            .entry((self.generation, token))
            .or_default() += 1;
        let (name, data, _) = &self.members[usize::try_from(token).unwrap()];
        if data.len() > max_bytes as usize && !name.contains("liar") {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        Ok(data.clone())
    }
}

fn stills() -> Registry {
    let mut stills = Registry::default();
    stills
        .register(Registration {
            provider: Box::new(lt_image::ImageProvider::reader()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    stills
}

fn registry(
    reads: &Reads,
    serve: impl FnMut(usize, &[u8]) -> Listing + Send + 'static,
) -> Registry {
    registry_gated(reads, &Gate::default(), serve)
}

fn registry_gated(
    reads: &Reads,
    gate: &Gate,
    serve: impl FnMut(usize, &[u8]) -> Listing + Send + 'static,
) -> Registry {
    let mut archives = Registry::default();
    archives
        .register(Registration {
            provider: Box::new(MockProvider {
                info: ProviderInfo {
                    id: "leafturn.solid-test".into(),
                    version: "1".into(),
                    media: vec![MediaClass::Archive],
                    extensions: vec!["solidtest".into()],
                },
                opens: 0,
                serve: Box::new(serve),
                reads: Arc::clone(reads),
                gate: Arc::clone(gate),
            }),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    archives
}

fn named(members: &Members) -> Listing {
    members
        .pages
        .iter()
        .enumerate()
        .map(|(n, page)| (format!("p{n}.jpg"), page.clone(), members.access))
        .collect()
}

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
    reads: Reads,
    book: Book,
}

impl Fixture {
    fn open(members: Members, solid_spool_bytes: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("spools");
        fs::create_dir(&root).unwrap();
        let reads = Reads::default();
        let mut archives = registry(&reads, move |_, _| named(&members));
        let path = dir.path().join("book.solidtest");
        fs::write(&path, b"archive-v1").unwrap();
        let book = Book::open_with_options(
            &path,
            &mut archives,
            stills(),
            &BookOptions {
                spool_root: Some(root.clone()),
                solid_spool_bytes,
                ..BookOptions::default()
            },
        )
        .unwrap();
        Self {
            dir,
            root,
            reads,
            book,
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("book.solidtest")
    }

    /// Decodes a page and checks it is the page asked for.
    fn read(&mut self, index: usize) {
        let page = self.book.decode(index).unwrap();
        assert_eq!(page.frame.shape.width, 1);
    }

    fn reads(&self, token: u64) -> u32 {
        self.reads
            .lock()
            .unwrap()
            .get(&(0, token))
            .copied()
            .unwrap_or(0)
    }

    fn spool_bytes(&self) -> u64 {
        spool_bytes(self.book.spool_directory().as_deref())
    }
}

fn spool_bytes(dir: Option<&Path>) -> u64 {
    dir.map_or(0, |dir| {
        // A member may be unlinked between the listing and its length.
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.unwrap().metadata().ok())
            .map(|meta| meta.len())
            .sum()
    })
}

fn spool_files(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

#[test]
fn backward_jumps_read_a_solid_or_forward_member_once() {
    for access in [AccessClass::SolidGroup, AccessClass::Forward] {
        let mut fixture = Fixture::open(
            Members {
                pages: pages(4),
                access,
            },
            DEFAULT_SOLID_SPOOL_BYTES,
        );
        assert!(fixture.book.spool_directory().is_none());
        for index in [0, 1, 2, 3, 3, 2, 1, 0, 2] {
            fixture.read(index);
        }
        for token in 0..4 {
            assert_eq!(fixture.reads(token), 1, "{access:?} member {token}");
        }
        let dir = fixture.book.spool_directory().unwrap();
        assert!(dir.starts_with(&fixture.root));
        assert_eq!(fixture.book.spool_file_count(), 4);
        assert_eq!(spool_files(&dir), 4);
    }
}

#[test]
fn random_members_and_a_zero_quota_never_create_a_spool_directory() {
    for (access, quota) in [
        (AccessClass::Random, DEFAULT_SOLID_SPOOL_BYTES),
        (AccessClass::SolidGroup, 0),
        (AccessClass::Forward, 0),
    ] {
        let mut fixture = Fixture::open(
            Members {
                pages: pages(3),
                access,
            },
            quota,
        );
        for index in [0, 1, 2, 2, 1, 0] {
            fixture.read(index);
        }
        assert!(fixture.book.spool_directory().is_none(), "{access:?}");
        assert_eq!(fixture.book.spool_file_count(), 0);
        assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 0);
        // Without a spool each backward turn reads the member again.
        assert_eq!(fixture.reads(0), 2);
        assert_eq!(fixture.reads(2), 2);
    }
}

#[test]
fn opening_and_listing_create_no_spool_directory() {
    let fixture = Fixture::open(
        Members {
            pages: pages(2),
            access: AccessClass::SolidGroup,
        },
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    assert!(fixture.book.spool_directory().is_none());
    assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 0);
}

#[test]
fn the_quota_evicts_the_least_recently_used_member_and_unlinks_its_file() {
    let pages = pages(4);
    let len = pages[0].len() as u64;
    let mut fixture = Fixture::open(
        Members {
            pages,
            access: AccessClass::SolidGroup,
        },
        2 * len,
    );
    for index in [0, 1, 2, 3] {
        fixture.read(index);
        assert!(fixture.spool_bytes() <= 2 * len);
    }
    let dir = fixture.book.spool_directory().unwrap();
    // 0 and 1 were evicted to make room, so only 2 and 3 are on disk.
    assert_eq!(spool_files(&dir), 2);
    assert_eq!(fixture.book.spool_file_count(), 2);
    assert_eq!(fixture.spool_bytes(), 2 * len);

    // The recent members hit the spool.
    for index in [3, 2, 3] {
        fixture.read(index);
    }
    assert_eq!((fixture.reads(2), fixture.reads(3)), (1, 1));

    // The evicted member restarts once, and now replaces the least recent.
    fixture.read(0);
    assert_eq!(fixture.reads(0), 2);
    assert!(fixture.spool_bytes() <= 2 * len);
    assert_eq!(spool_files(&dir), 2);
    fixture.read(3);
    assert_eq!(fixture.reads(3), 1, "3 was used after 2");
    fixture.read(2);
    assert_eq!(fixture.reads(2), 2, "2 was the least recently used");
    assert_eq!(fixture.spool_bytes(), 2 * len);
    assert_eq!(spool_files(&dir), 2);
}

#[test]
fn a_member_over_the_quota_decodes_without_a_spool() {
    let pages = pages(2);
    let len = pages[0].len() as u64;
    let mut fixture = Fixture::open(
        Members {
            pages,
            access: AccessClass::Forward,
        },
        len - 1,
    );
    for index in [0, 1, 0] {
        fixture.read(index);
    }
    assert!(fixture.book.spool_directory().is_none());
    assert_eq!(fixture.reads(0), 2);
    assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 0);
}

#[test]
fn a_changed_archive_is_never_served_from_the_spool() {
    let mut fixture = Fixture::open(
        Members {
            pages: pages(2),
            access: AccessClass::SolidGroup,
        },
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    fixture.read(0);
    fixture.read(0);
    assert_eq!(fixture.reads(0), 1);
    fs::write(fixture.path(), b"archive-v2, different size").unwrap();
    assert!(matches!(fixture.book.decode(0), Err(BookError::Changed)));
    assert_eq!(fixture.reads(0), 1);
}

#[test]
fn cancelling_before_a_spooled_read_returns_cancelled() {
    let mut fixture = Fixture::open(
        Members {
            pages: pages(2),
            access: AccessClass::SolidGroup,
        },
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    fixture.read(0);
    let request = fixture.book.order().request(0).unwrap();
    let page = fixture.book.page_decode(request).unwrap();
    let result = page.decode(
        &mut fixture.book.stills,
        DecodeQuality::Detail,
        DecodeBudget::default(),
        Arc::new(AtomicBool::new(true)),
    );
    assert!(matches!(
        result,
        Err(BookError::Provider(ProviderError::Cancelled))
    ));
    assert_eq!(fixture.reads(0), 1);
}

#[test]
fn a_missing_or_truncated_spool_file_falls_back_to_the_session() {
    let pages = pages(3);
    let len = pages[0].len() as u64;
    let mut fixture = Fixture::open(
        Members {
            pages,
            access: AccessClass::SolidGroup,
        },
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    for index in 0..3 {
        fixture.read(index);
    }
    let dir = fixture.book.spool_directory().unwrap();
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    fs::remove_file(&files[0]).unwrap();
    fs::write(&files[1], b"short").unwrap();
    for index in 0..3 {
        fixture.read(index);
    }
    // Files are named in write order: members 0 and 1 fell back, 2 hit.
    assert_eq!(
        (fixture.reads(0), fixture.reads(1), fixture.reads(2)),
        (2, 2, 1)
    );
    // The stale entries were replaced by whole files.
    assert_eq!(fixture.spool_bytes(), 3 * len);
    assert_eq!(spool_files(&dir), 3);
    for index in 0..3 {
        fixture.read(index);
    }
    assert_eq!(
        (fixture.reads(0), fixture.reads(1), fixture.reads(2)),
        (2, 2, 1)
    );
}

#[test]
fn a_spool_that_cannot_write_never_fails_a_read() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("not-a-directory");
    fs::write(&blocker, b"x").unwrap();
    let reads = Reads::default();
    let members = Members {
        pages: pages(2),
        access: AccessClass::SolidGroup,
    };
    let mut archives = registry(&reads, move |_, _| named(&members));
    let path = dir.path().join("book.solidtest");
    fs::write(&path, b"archive-v1").unwrap();
    let mut book = Book::open_with_options(
        &path,
        &mut archives,
        stills(),
        &BookOptions {
            spool_root: Some(blocker.join("below")),
            ..BookOptions::default()
        },
    )
    .unwrap();
    for index in [0, 1, 0] {
        assert_eq!(book.decode(index).unwrap().frame.shape.width, 1);
    }
    assert!(book.spool_directory().is_none());
    assert_eq!(book.spool_file_count(), 0);
}

#[test]
fn dropping_the_book_and_every_page_capability_removes_the_spool_directory() {
    let mut fixture = Fixture::open(
        Members {
            pages: pages(2),
            access: AccessClass::SolidGroup,
        },
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    fixture.read(0);
    fixture.read(1);
    let dir = fixture.book.spool_directory().unwrap();
    let request = fixture.book.order().request(1).unwrap();
    let detached = fixture.book.page_decode(request).unwrap();
    let Fixture {
        dir: _guard,
        root,
        reads,
        book,
    } = fixture;
    drop(book);
    assert!(dir.exists(), "a page capability keeps the spool alive");
    let decoded = detached
        .decode(
            &mut stills(),
            DecodeQuality::Detail,
            DecodeBudget::default(),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    assert_eq!(decoded.frame.shape.width, 1);
    assert_eq!(reads.lock().unwrap()[&(0, 1)], 1, "served from the spool");
    drop(detached);
    assert!(!dir.exists());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn concurrent_readers_never_exceed_the_quota() {
    let pages = pages(6);
    let len = pages[0].len() as u64;
    let quota = 2 * len;
    let fixture = Fixture::open(
        Members {
            pages,
            access: AccessClass::SolidGroup,
        },
        quota,
    );
    let decodes: Vec<_> = (0..6)
        .map(|index| {
            let request = fixture.book.order().request(index).unwrap();
            Arc::new(fixture.book.page_decode(request).unwrap())
        })
        .collect();
    let dir = Arc::new(Mutex::new(None::<PathBuf>));
    std::thread::scope(|scope| {
        for worker in 0..4_usize {
            let decodes = &decodes;
            let dir = &dir;
            let stills = Mutex::new(stills());
            scope.spawn(move || {
                for round in 0..24_usize {
                    let page = &decodes[(worker * 5 + round * 7) % decodes.len()];
                    page.decode(
                        &mut stills.lock().unwrap(),
                        DecodeQuality::Detail,
                        DecodeBudget::default(),
                        Arc::new(AtomicBool::new(false)),
                    )
                    .unwrap();
                    let dir = dir.lock().unwrap().clone();
                    assert!(spool_bytes(dir.as_deref()) <= quota);
                }
            });
            if worker == 0 {
                // The directory exists once a member was spooled.
                std::thread::yield_now();
            }
        }
        scope.spawn(|| {
            for _ in 0..200 {
                *dir.lock().unwrap() = fixture.book.spool_directory();
                std::thread::yield_now();
            }
        });
    });
    assert!(fixture.spool_bytes() <= quota);
}

/// A book whose only members are inner archives, so the outer listing holds
/// `inner.solidtest` and the inner archive holds the pages.
struct Nested {
    dir: tempfile::TempDir,
    reads: Reads,
    gate: Gate,
    book: Book,
}

impl Nested {
    fn open(members: Members, limits: NestedArchiveLimits, solid_spool_bytes: u64) -> Self {
        Self::open_tweaked(members, limits, solid_spool_bytes, |_| {})
    }

    fn open_tweaked(
        members: Members,
        limits: NestedArchiveLimits,
        solid_spool_bytes: u64,
        tweak: fn(&mut Listing),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("spools");
        fs::create_dir(&root).unwrap();
        let reads = Reads::default();
        let gate = Gate::default();
        let access = members.access;
        let mut archives = registry_gated(&reads, &gate, move |_, head| {
            if head.starts_with(b"OUTER") {
                vec![("inner.solidtest".into(), b"INNER-archive".to_vec(), access)]
            } else {
                let mut listing = named(&members);
                tweak(&mut listing);
                listing
            }
        });
        let path = dir.path().join("outer.solidtest");
        fs::write(&path, b"OUTER-archive").unwrap();
        let book = Book::open_with_options(
            &path,
            &mut archives,
            stills(),
            &BookOptions {
                nested: limits,
                spool_root: Some(root),
                solid_spool_bytes,
                ..BookOptions::default()
            },
        )
        .unwrap();
        Self {
            dir,
            reads,
            gate,
            book,
        }
    }

    fn inner_reads(&self, token: u64) -> u32 {
        self.reads
            .lock()
            .unwrap()
            .get(&(1, token))
            .copied()
            .unwrap_or(0)
    }
}

#[test]
fn a_nested_provider_container_spools_backward_jumps() {
    let mut nested = Nested::open(
        Members {
            pages: pages(3),
            access: AccessClass::SolidGroup,
        },
        NestedArchiveLimits::DEFAULT,
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    for index in [0, 1, 2, 2, 1, 0] {
        assert_eq!(nested.book.decode(index).unwrap().frame.shape.width, 1);
    }
    for token in 0..3 {
        assert_eq!(nested.inner_reads(token), 1);
    }
    // The inner archive's own spool file and the three members.
    assert_eq!(nested.book.spool_file_count(), 4);
    let dir = nested.book.spool_directory().unwrap();
    drop(nested.book);
    assert!(!dir.exists());
    drop(nested.dir);
}

#[test]
fn a_nested_spool_never_exceeds_the_nested_spool_limit() {
    let pages = pages(3);
    let len = pages[0].len() as u64;
    let inner = b"INNER-archive".len() as u64;
    // The inner archive and one member fit; two members do not.
    let limits = NestedArchiveLimits {
        max_spool_bytes: inner + len + len / 2,
        ..NestedArchiveLimits::DEFAULT
    };
    let mut nested = Nested::open(
        Members {
            pages,
            access: AccessClass::Forward,
        },
        limits,
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    for index in [0, 1, 2, 2, 1, 0, 1] {
        assert_eq!(nested.book.decode(index).unwrap().frame.shape.width, 1);
        assert!(spool_bytes(nested.book.spool_directory().as_deref()) <= limits.max_spool_bytes);
    }
    // Only the latest member fits, so it hits and the others restart.
    assert_eq!(nested.inner_reads(2), 1);
    assert!(nested.inner_reads(0) > 1);
    assert_eq!(
        spool_bytes(nested.book.spool_directory().as_deref()),
        inner + len
    );
}

#[test]
fn a_nested_book_with_a_zero_quota_spools_only_the_inner_archive() {
    let mut nested = Nested::open(
        Members {
            pages: pages(2),
            access: AccessClass::SolidGroup,
        },
        NestedArchiveLimits::DEFAULT,
        0,
    );
    for index in [0, 1, 0] {
        nested.book.decode(index).unwrap();
    }
    assert_eq!(nested.inner_reads(0), 2);
    assert_eq!(nested.book.spool_file_count(), 1);
}

#[test]
fn nested_spool_hits_charge_no_expansion_budget() {
    let pages = pages(3);
    let len = pages[0].len() as u64;
    // The inner archive and each page expand once and not a byte more.
    let limits = NestedArchiveLimits {
        max_expanded_bytes: b"INNER-archive".len() as u64 + 3 * len,
        ..NestedArchiveLimits::DEFAULT
    };
    let mut nested = Nested::open(
        Members {
            pages,
            access: AccessClass::SolidGroup,
        },
        limits,
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    for index in [0, 1, 2, 1, 0, 2, 0, 1] {
        assert_eq!(nested.book.decode(index).unwrap().frame.shape.width, 1);
    }
    for token in 0..3 {
        assert_eq!(nested.inner_reads(token), 1);
    }
}

#[test]
fn a_nested_member_over_its_declared_size_is_not_spooled() {
    let mut nested = Nested::open_tweaked(
        Members {
            pages: pages(2),
            access: AccessClass::Forward,
        },
        NestedArchiveLimits::DEFAULT,
        DEFAULT_SOLID_SPOOL_BYTES,
        |listing| listing[0].0 = "p0-liar.jpg".into(),
    );
    for _ in 0..2 {
        assert!(matches!(
            nested.book.decode(0),
            Err(BookError::Provider(ProviderError::OutputRejected(_)))
        ));
    }
    // Both attempts read the member: nothing was kept, and only the inner
    // archive's own file is in the spool.
    assert_eq!(nested.inner_reads(0), 2);
    assert_eq!(nested.book.spool_file_count(), 1);
}

#[test]
fn a_nested_member_over_the_expansion_ratio_is_not_spooled() {
    // Over the ratio's grace size, from a few bytes of compressed input.
    let mut nested = Nested::open(
        Members {
            pages: padded_pages(2, 70 << 10),
            access: AccessClass::SolidGroup,
        },
        NestedArchiveLimits::DEFAULT,
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    for _ in 0..2 {
        assert!(matches!(
            nested.book.decode(0),
            Err(BookError::LimitExceeded(
                lt_core::archive_budget::BudgetLimit::ExpansionRatio { .. }
            ))
        ));
    }
    assert_eq!(nested.inner_reads(0), 2);
    assert_eq!(nested.book.spool_file_count(), 1);
}

#[cfg(unix)]
#[test]
fn a_spooled_entry_replaced_by_a_symlink_is_read_from_the_session() {
    let mut fixture = Fixture::open(
        Members {
            pages: pages(2),
            access: AccessClass::SolidGroup,
        },
        DEFAULT_SOLID_SPOOL_BYTES,
    );
    fixture.read(0);
    fixture.read(1);
    let dir = fixture.book.spool_directory().unwrap();
    let decoy = fixture.dir.path().join("decoy");
    fs::write(&decoy, vec![0_u8; pages(2)[0].len()]).unwrap();
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&decoy, &path).unwrap();
    }
    for index in [0, 1] {
        fixture.read(index);
    }
    assert_eq!((fixture.reads(0), fixture.reads(1)), (2, 2));
    assert_eq!(fs::read(&decoy).unwrap(), vec![0_u8; pages(2)[0].len()]);
    // The links were unlinked and the members spooled again as whole files.
    assert_eq!(fixture.spool_bytes(), 2 * pages(2)[0].len() as u64);
}

#[test]
fn concurrent_nested_reads_expand_a_member_once_when_the_budget_allows_one() {
    for _ in 0..6 {
        let pages = pages(1);
        let len = pages[0].len() as u64;
        // The inner archive and one expansion of the page, nothing more.
        let limits = NestedArchiveLimits {
            max_expanded_bytes: b"INNER-archive".len() as u64 + len,
            ..NestedArchiveLimits::DEFAULT
        };
        let nested = Nested::open(
            Members {
                pages,
                access: AccessClass::SolidGroup,
            },
            limits,
            DEFAULT_SOLID_SPOOL_BYTES,
        );
        let entered = Arc::new(std::sync::Barrier::new(2));
        let proceed = Arc::new(std::sync::Barrier::new(2));
        *nested.gate.lock().unwrap() = Some((Arc::clone(&entered), Arc::clone(&proceed)));
        let request = nested.book.order().request(0).unwrap();
        let first = nested.book.page_decode(request).unwrap();
        let second = nested.book.page_decode(request).unwrap();
        let decode = |page: &PageDecode| {
            page.decode(
                &mut stills(),
                DecodeQuality::Detail,
                DecodeBudget::default(),
                Arc::new(AtomicBool::new(false)),
            )
        };
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| decode(&first));
            // The first read is inside the member read, holding the session.
            entered.wait();
            let b = scope.spawn(|| decode(&second));
            // Give the second time to miss the spool and queue on the session.
            std::thread::sleep(std::time::Duration::from_millis(40));
            proceed.wait();
            (a.join().unwrap(), b.join().unwrap())
        });
        a.unwrap();
        b.unwrap();
        assert_eq!(nested.inner_reads(0), 1);
    }
}
