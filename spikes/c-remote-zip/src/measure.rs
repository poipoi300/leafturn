//! One distant seek through the product ZIP path, on a medium that is modelled or real.

use crate::fixture::{Archive, Target};
use lt_format_api::ProviderError;
use lt_format_host::{
    book::{
        Book, BookError, CodecInputBudget, DecodeBudget, DecodeQuality, DecodedPage, PageDecode,
        PageOrdering, ZipOptions,
    },
    registry::{Executor, Registration, Registry},
    source::Medium,
};
use lt_provider_zip::REMOTE_READ;
use lt_source::{ByteSource, CountingSource, FileSource, Link, LinkProfile, ShapedSource};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// What PLAN §12 allows on top of the member and the directory.
pub const SLACK_BYTES: u64 = 512 << 10;

/// PLAN §12's first-preview gate for a distant seek.
pub const FIRST_PREVIEW_P95: Duration = Duration::from_millis(1500);

/// Still-image providers for a measured book.
#[must_use]
pub fn stills() -> Registry {
    let mut registry = Registry::default();
    registry
        .register(Registration {
            provider: Box::new(lt_png::PngProvider::reader()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .expect("an empty registry takes the PNG provider");
    registry
        .register(Registration {
            provider: Box::new(lt_image::ImageProvider::reader()),
            executor: Executor::Builtin,
            priority: 1,
        })
        .expect("the image provider has its own ID");
    registry
}

/// ZIP options that read every file through a simulated link, fetching
/// members `chunk` bytes at a time.
#[must_use]
pub fn shaped(link: &Arc<Link>, chunk: usize) -> ZipOptions {
    let link = Arc::clone(link);
    let medium = Medium::new(move |path| {
        let source = ShapedSource::new(FileSource::open(path)?, Arc::clone(&link));
        Ok(Arc::new(source) as Arc<dyn ByteSource>)
    });
    ZipOptions {
        medium: Some(medium.with_remote_read(chunk)),
        ..ZipOptions::default()
    }
}

const MIB: u64 = 1 << 20;

/// The input credit the reader reserves for a member before it knows the codec.
fn input_credit(encoded: u64) -> u64 {
    encoded + encoded.next_power_of_two()
}

/// What the reader's credit callback asks for once the head has chosen a
/// codec: the image provider's metadata credit on top of the member's.
fn codec_input_credit(provider: &str, head: &[u8], encoded: u64, member: bool) -> u64 {
    let initial = input_credit(encoded);
    if provider != lt_image::ImageProvider::ID {
        return initial;
    }
    initial
        + if member {
            lt_image::ImageProvider::metadata_credit(head, encoded)
        } else {
            lt_image::ImageProvider::local_input_credit(head, encoded)
        }
}

/// Whether the scheduler would admit a preview job with this input credit
/// and scratch workspace (plus the 2 MiB of staging and 8 MiB of output the
/// reader adds): a credit it would answer `TooLarge` is a preview the reader
/// cannot show, however the decoder fares.
#[must_use]
pub fn reader_admits(input: u64, workspace: u64) -> bool {
    let limits = lt_sched::still::Limits::default();
    let scratch = workspace + 2 * MIB;
    input <= limits.input && scratch <= limits.scratch && input + scratch + 8 * MIB <= limits.bytes
}

/// Decodes a preview as the reader does: with its input credit, and again
/// with the credit the codec asked for when the first attempt was refused.
/// A refused attempt must not cost a second fetch of the member.
///
/// # Errors
///
/// Any book or decode failure, the cancellation included.
pub fn decode_as_the_reader(
    page: &PageDecode,
    cancelled: &Arc<AtomicBool>,
) -> Result<DecodedPage, BookError> {
    let encoded = page.encoded_bytes();
    let initial = input_credit(encoded);
    // A preview's first reservation: a 24 MiB scratch lease less the 2 MiB of
    // staging, and a 4 MiB frame.
    let mut reserved = initial;
    let mut workspace = 22 * MIB;
    let mut outcome = None;
    // The reader resubmits a refused job with the credit that was named, for
    // input and then for scratch; the member must not be fetched again for it.
    for _ in 0..3 {
        if !reader_admits(reserved, workspace) {
            return Err(ProviderError::LimitExceeded(lt_format_api::Limit::Memory).into());
        }
        let budget = DecodeBudget {
            input: encoded,
            codec_input: Some(CodecInputBudget {
                reserved,
                required: codec_input_credit,
            }),
            scratch: workspace,
            frame: 4 * MIB,
            narrow: false,
        };
        match page.decode(
            &mut stills(),
            DecodeQuality::Preview,
            budget,
            Arc::clone(cancelled),
        ) {
            Err(BookError::InputRequired(required)) => reserved = required.max(initial),
            Err(BookError::ScratchRequired(required)) => workspace = required,
            done => {
                outcome = Some(done);
                break;
            }
        }
    }
    outcome.unwrap_or(Err(BookError::Empty))
}

/// Bytes and link time spent in one phase of a seek.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Phase {
    /// Bytes the medium returned.
    pub bytes: u64,
    /// Read calls that returned them.
    pub reads: usize,
    /// Link time spent in those reads.
    pub time: Duration,
}

impl Phase {
    /// The share of [`Self::time`] spent waiting on round trips: one per read.
    #[must_use]
    pub fn round_trips(&self, profile: LinkProfile) -> Duration {
        profile.rtt * u32::try_from(self.reads).unwrap_or(u32::MAX)
    }

    /// The share of [`Self::time`] spent moving bytes.
    #[must_use]
    pub fn transfer(&self, profile: LinkProfile) -> Duration {
        self.time.saturating_sub(self.round_trips(profile))
    }
}

/// A cold open of a remote ZIP followed by a jump to a distant page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seek {
    /// The page jumped to.
    pub target: Target,
    /// Opening the book: end record and the first rows.
    pub open: Phase,
    /// Finding the page in the directory: the windows a lookup by name reads,
    /// or the rest of the listing.
    pub directory: Phase,
    /// Fetching the page's member.
    pub member: Phase,
    /// Wall-clock work of opening the book, which the link does not model.
    pub open_wall: Duration,
    /// Wall-clock work of listing (and sorting) the book and finding the page.
    pub listing_wall: Duration,
    /// Wall-clock decode of the preview, which the link does not model.
    pub decode_wall: Duration,
    /// The longest edge of the preview decoded, which tells the full-size
    /// page that was asked for from the one-pixel fillers around it.
    pub preview_edge: u32,
}

impl Seek {
    /// Bytes read from the medium in total.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.open.bytes + self.directory.bytes + self.member.bytes
    }

    /// Link time in total, before the decode.
    #[must_use]
    pub fn link_time(&self) -> Duration {
        self.open.time + self.directory.time + self.member.time
    }

    /// Wall-clock work of opening, listing and decoding.
    #[must_use]
    pub fn wall(&self) -> Duration {
        self.open_wall + self.listing_wall + self.decode_wall
    }

    /// Time to the first preview: link time plus the wall-clock work of
    /// opening, listing and decoding.
    #[must_use]
    pub fn first_preview(&self) -> Duration {
        self.link_time() + self.wall()
    }

    /// The same once the directory is already fetched: member and decode only.
    #[must_use]
    pub fn prefetched(&self) -> Duration {
        self.member.time + self.decode_wall
    }

    /// What PLAN §12 permits for this seek: the member, the directory and the slack.
    #[must_use]
    pub fn byte_allowance(&self, archive: &Archive) -> u64 {
        self.target.member_span + archive.directory.size + SLACK_BYTES
    }
}

fn phase(link: &Link, from: &mut (usize, Duration)) -> Phase {
    let reads = link.reads();
    let taken = &reads[from.0..];
    let phase = Phase {
        bytes: taken.iter().map(|read| read.bytes as u64).sum(),
        reads: taken.len(),
        time: link.elapsed() - from.1,
    };
    *from = (reads.len(), link.elapsed());
    phase
}

fn preview_edge(page: &DecodedPage) -> u32 {
    page.frame.shape.width.max(page.frame.shape.height)
}

/// Opens `archive` cold on a link and decodes the preview of `target`,
/// finding it by its member's name as a reader resuming a remembered page
/// would ([`Book::seek_page`]), before the listing is finished.
///
/// # Errors
///
/// Any book or decode failure, and [`BookError::Empty`] if the name is not found.
pub fn distant_seek(
    archive: &Archive,
    profile: LinkProfile,
    target: Target,
) -> Result<Seek, BookError> {
    distant_seek_chunked(archive, profile, REMOTE_READ, target)
}

/// [`distant_seek`] with members fetched `chunk` bytes at a time.
///
/// # Errors
///
/// Any book or decode failure.
pub fn distant_seek_chunked(
    archive: &Archive,
    profile: LinkProfile,
    chunk: usize,
    target: Target,
) -> Result<Seek, BookError> {
    let link = Link::new(profile);
    let options = shaped(&link, chunk);
    let mut mark = (0, Duration::ZERO);
    let opening = Instant::now();
    let book = Book::open_zip(&archive.path, stills(), &options)?;
    let open_wall = opening.elapsed();
    let open = phase(&link, &mut mark);
    let listing = Instant::now();
    let page = book
        .seek_page(archive.member_name(target).as_bytes(), 0)?
        .ok_or(BookError::Empty)?;
    let listing_wall = listing.elapsed();
    let directory = phase(&link, &mut mark);
    let started = Instant::now();
    let decoded = decode_as_the_reader(&page, &Arc::new(AtomicBool::new(false)))?;
    let decode_wall = started.elapsed();
    let member = phase(&link, &mut mark);
    Ok(Seek {
        target,
        open,
        directory,
        member,
        open_wall,
        listing_wall,
        decode_wall,
        preview_edge: preview_edge(&decoded),
    })
}

/// What a first-page open waits for before it picks the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listing {
    /// The rows the opening read, as the reader does: it shows the first page
    /// of the opening prefix in the asked order and lists the rest afterwards,
    /// keeping that page.
    Prefix,
    /// The whole directory, so the page is the first of the completed order.
    Complete,
}

/// A cold open that shows the book's first page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FirstPage {
    /// The open, the listing the order needed, and the page.
    pub seek: Seek,
    /// Whether the completed, sorted listing starts on the same page occurrence.
    pub settled: bool,
}

/// Opens `archive` cold on a link and decodes the preview of its first page
/// in `ordering`, which must be `target`, after waiting for `listing`.
///
/// The completed listing is checked afterwards, outside the timed phases.
///
/// # Errors
///
/// Any book or decode failure.
pub fn first_page(
    archive: &Archive,
    profile: LinkProfile,
    ordering: PageOrdering,
    listing: Listing,
    target: Target,
) -> Result<FirstPage, BookError> {
    let link = Link::new(profile);
    let options = shaped(&link, REMOTE_READ);
    let mut mark = (0, Duration::ZERO);
    let opening = Instant::now();
    let mut book = Book::open_zip(&archive.path, stills(), &options)?;
    let open_wall = opening.elapsed();
    let open = phase(&link, &mut mark);
    let listed = Instant::now();
    if listing == Listing::Complete {
        book.finish_listing()?;
    }
    book.sort(ordering);
    let request = book.order().request(0).ok_or(BookError::Empty)?;
    let page = book.page_decode(request)?;
    let listing_wall = listed.elapsed();
    let directory = phase(&link, &mut mark);
    let started = Instant::now();
    let decoded = decode_as_the_reader(&page, &Arc::new(AtomicBool::new(false)))?;
    let decode_wall = started.elapsed();
    let member = phase(&link, &mut mark);
    let shown = book.locator(request.handle());
    book.finish_listing()?;
    let first = book.order().request(0).ok_or(BookError::Empty)?;
    Ok(FirstPage {
        seek: Seek {
            target,
            open,
            directory,
            member,
            open_wall,
            listing_wall,
            decode_wall,
            preview_edge: preview_edge(&decoded),
        },
        settled: shown.is_some() && book.locator(first.handle()) == shown,
    })
}

/// How a cancel raised during a member fetch ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cancel {
    /// The decode stopped; the time is the link time between the request and the stop.
    Acknowledged(Duration),
    /// The member finished before the cancel was due.
    Completed,
}

/// Raises a cancel `after` into the member fetch of `target` and reports
/// when the decode stops.
///
/// A read in flight cannot be interrupted, so the acknowledgement lasts until
/// that read returns: at most one read's cost. This is the case of a source
/// that returns promptly; a read the mount never answers is measured by
/// [`crate::blocked`].
///
/// # Errors
///
/// A book failure other than the cancellation.
pub fn cancel_during_member(
    archive: &Archive,
    profile: LinkProfile,
    chunk: usize,
    target: Target,
    after: Duration,
) -> Result<Cancel, BookError> {
    let link = Link::new(profile);
    let options = shaped(&link, chunk);
    let mut book = Book::open_zip(&archive.path, stills(), &options)?;
    book.finish_listing()?;
    let request = book
        .order()
        .request(target.ordinal)
        .ok_or(BookError::Empty)?;
    let page = book.page_decode(request)?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let due = link.elapsed() + after;
    {
        let cancelled = Arc::clone(&cancelled);
        link.trigger_at(due, move || cancelled.store(true, Ordering::Release));
    }
    let outcome = decode_as_the_reader(&page, &cancelled);
    match outcome {
        Ok(_) => Ok(Cancel::Completed),
        Err(BookError::Provider(ProviderError::Cancelled)) => {
            Ok(Cancel::Acknowledged(link.elapsed().saturating_sub(due)))
        }
        Err(error) => Err(error),
    }
}

/// One seek straight from the file, with no model between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Direct {
    /// Whether the OS was asked to drop the file's page cache first, on a
    /// filesystem where that can work. Residency is not verified.
    pub evicted: bool,
    /// Bytes the reader asked the file for.
    pub bytes: u64,
    /// Wall-clock time from open to the first preview.
    pub elapsed: Duration,
}

/// Asks the OS to drop the file's cached pages, and reports whether that can
/// have worked. Only Linux offers this without privileges; advice succeeds on
/// a file in tmpfs, whose pages are the file, so that counts as not evicted.
/// Residency is not verified.
#[must_use]
pub fn evict_cache(path: &std::path::Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        const TMPFS: i128 = 0x0102_1994;
        const RAMFS: i128 = 0x8584_58F6;
        std::fs::File::open(path).is_ok_and(|file| {
            let on_disk = rustix::fs::fstatfs(&file)
                .is_ok_and(|stat| !matches!(i128::from(stat.f_type) & 0xFFFF_FFFF, TMPFS | RAMFS));
            on_disk && rustix::fs::fadvise(&file, 0, None, rustix::fs::Advice::DontNeed).is_ok()
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

/// Opens `archive` and decodes the preview of `target` from the file itself,
/// found by name as [`distant_seek`] finds it, metering the bytes read.
///
/// # Errors
///
/// Any book or decode failure.
pub fn direct_seek(archive: &Archive, target: Target) -> Result<Direct, BookError> {
    let evicted = evict_cache(&archive.path);
    let meter: Arc<std::sync::Mutex<Option<Arc<CountingSource<FileSource>>>>> = Arc::default();
    let options = ZipOptions {
        medium: Some(Medium::new({
            let meter = Arc::clone(&meter);
            move |path| {
                let source = Arc::new(CountingSource::new(FileSource::open(path)?));
                *meter.lock().expect("meter") = Some(Arc::clone(&source));
                Ok(source as Arc<dyn ByteSource>)
            }
        })),
        ..ZipOptions::default()
    };
    let started = Instant::now();
    let book = Book::open_zip(&archive.path, stills(), &options)?;
    let page = book
        .seek_page(archive.member_name(target).as_bytes(), 0)?
        .ok_or(BookError::Empty)?;
    decode_as_the_reader(&page, &Arc::new(AtomicBool::new(false)))?;
    let elapsed = started.elapsed();
    let bytes = meter
        .lock()
        .expect("meter")
        .as_ref()
        .map_or(0, |source| source.stats().bytes_read);
    Ok(Direct {
        evicted,
        bytes,
        elapsed,
    })
}

/// The `percent`-th percentile (nearest rank) of `samples`, which need not be sorted.
///
/// # Panics
///
/// If `samples` is empty.
#[must_use]
pub fn percentile<T: Ord + Copy>(samples: &[T], percent: usize) -> T {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted[rank.min(sorted.len()) - 1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{ArchiveSpec, build};

    fn archive(dir: &std::path::Path, entries: usize, edge: u32) -> Archive {
        let spec = ArchiveSpec::png(entries, vec![entries - 3], edge);
        build(&dir.join("a.zip"), &spec).unwrap()
    }

    #[test]
    fn a_seek_accounts_for_every_byte_and_read() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path(), 300, 64);
        let seek =
            distant_seek(&archive, LinkProfile::SHARE_40MS_20MIB, archive.targets[0]).unwrap();
        assert_eq!(
            seek.bytes(),
            seek.open.bytes + seek.directory.bytes + seek.member.bytes
        );
        // A 300-entry directory fits the windows the opening already fetched.
        assert!(seek.open.reads > 0 && seek.member.reads > 0);
        assert_eq!(seek.directory.reads, 0);
        // A member smaller than one read may take a little of the next record with it.
        assert!(seek.member.bytes > 0);
        assert!(seek.member.bytes <= seek.target.member_span + lt_provider_zip::LOCAL_EXTRA_SLACK);
        assert!(seek.link_time() >= Duration::from_millis(40) * 3);
        assert!(seek.first_preview() >= seek.link_time());
        assert!(seek.prefetched() < seek.first_preview());
        assert_eq!(
            seek.byte_allowance(&archive),
            seek.target.member_span + archive.directory.size + SLACK_BYTES
        );
    }

    #[test]
    fn a_phase_splits_its_time_into_round_trips_and_transfer() {
        let profile = LinkProfile::SHARE_40MS_20MIB;
        let phase = Phase {
            bytes: 2 << 20,
            reads: 2,
            time: profile.read_cost(1 << 20) * 2,
        };
        assert_eq!(phase.round_trips(profile), Duration::from_millis(80));
        assert_eq!(phase.transfer(profile), Duration::from_millis(100));
        assert_eq!(Phase::default().transfer(profile), Duration::ZERO);
    }

    fn first(archive: &Archive, ordering: PageOrdering, listing: Listing) -> FirstPage {
        let profile = LinkProfile::SHARE_40MS_20MIB;
        first_page(archive, profile, ordering, listing, archive.targets[0]).unwrap()
    }

    #[test]
    fn the_first_page_in_entry_order_costs_the_same_whatever_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        // Directories of about 1.2 and 3.6 MiB, which take several windows to list.
        let [small, large] = [20_000, 60_000].map(|entries| {
            let path = dir.path().join(format!("{entries}.zip"));
            build(&path, &ArchiveSpec::png(entries, vec![0], 256)).unwrap()
        });
        assert!(small.directory.size > 1 << 20);
        let opens =
            [small, large].map(|archive| first(&archive, PageOrdering::Entry, Listing::Prefix));
        for open in &opens {
            assert!(open.settled);
            assert_eq!(open.seek.directory.reads, 0);
            // The registry's head probe, the end record and the first window.
            assert_eq!(open.seek.open.reads, 3);
            assert!(open.seek.link_time() <= FIRST_PREVIEW_P95);
        }
        assert_eq!(opens[0].seek.link_time(), opens[1].seek.link_time());
        assert_eq!(opens[0].seek.bytes(), opens[1].seek.bytes());
    }

    #[test]
    fn a_file_name_first_page_waits_for_the_directory_only_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let archive = build(
            &dir.path().join("large.zip"),
            &ArchiveSpec::png(20_000, vec![0], 64),
        )
        .unwrap();
        let prefix = first(&archive, PageOrdering::FileName, Listing::Prefix);
        let complete = first(&archive, PageOrdering::FileName, Listing::Complete);
        assert!(prefix.settled && complete.settled);
        assert_eq!(prefix.seek.directory.reads, 0);
        assert!(complete.seek.directory.reads > 1);
        assert!(complete.seek.link_time() > prefix.seek.link_time());
        // Every directory byte, once.
        let listed = complete.seek.open.bytes + complete.seek.directory.bytes;
        assert!(listed >= archive.directory.size);
        // Plus the registry's 64 KiB head probe and the end record's window.
        assert!(listed <= archive.directory.size + 65_536 + 65_557);
    }

    #[test]
    fn a_prefix_that_misses_the_first_name_is_not_settled() {
        use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reversed.zip");
        let page = crate::fixture::noise_png(4, 1);
        let mut zip = ZipBuilder::new(std::fs::File::create(&path).unwrap());
        // Names fall in archive order, so the first name is the last entry,
        // past the hundred rows the opening reads.
        for ordinal in (0..300).rev() {
            let name = format!("page-{ordinal:03}.png");
            zip.add(MemberSpec::stored(name.as_bytes()), &page).unwrap();
        }
        zip.finish(b"", Zip64::Auto).unwrap();
        let file = lt_source::FileSource::open(&path).unwrap();
        let archive = Archive {
            len: std::fs::metadata(&path).unwrap().len(),
            directory: lt_provider_zip::locate_directory(&file).unwrap(),
            path,
            targets: vec![Target {
                ordinal: 0,
                member_span: 0,
            }],
            format: crate::fixture::Format::Png,
        };
        assert!(!first(&archive, PageOrdering::FileName, Listing::Prefix).settled);
        assert!(first(&archive, PageOrdering::FileName, Listing::Complete).settled);
        assert!(first(&archive, PageOrdering::Entry, Listing::Prefix).settled);
    }

    #[test]
    fn a_cancel_is_acknowledged_when_the_read_in_flight_returns() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive(dir.path(), 40, 512);
        let profile = LinkProfile::SHARE_40MS_20MIB;
        let cancel = cancel_during_member(
            &archive,
            profile,
            REMOTE_READ,
            archive.targets[0],
            Duration::from_millis(1),
        )
        .unwrap();
        let Cancel::Acknowledged(ack) = cancel else {
            panic!("the member takes longer than 1 ms")
        };
        assert!(ack <= profile.read_cost(lt_source::MAX_READ_AT));
        let late = cancel_during_member(
            &archive,
            profile,
            REMOTE_READ,
            archive.targets[0],
            Duration::from_secs(60),
        )
        .unwrap();
        assert_eq!(late, Cancel::Completed);
    }

    #[test]
    fn the_reader_admits_only_credits_the_scheduler_would() {
        // The reader's first preview reservation for a small member.
        assert!(reader_admits(2 * MIB, 22 * MIB));
        // An 8 MiB JPEG asks for 64 MiB and a little more of input credit.
        assert!(!reader_admits(67_239_936, 22 * MIB));
        assert!(!reader_admits(MIB, 127 * MIB));
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let samples = [5, 1, 4, 2, 3, 9, 8, 7, 6, 10];
        assert_eq!(percentile(&samples, 50), 5);
        assert_eq!(percentile(&samples, 95), 10);
        assert_eq!(percentile(&samples, 0), 1);
    }

    #[test]
    fn a_distant_page_of_a_large_directory_is_found_by_one_window_and_decodes_whole() {
        use lt_provider_zip::SMALL_DIRECTORY_BYTES;

        let dir = tempfile::tempdir().unwrap();
        for (label, spec) in [
            ("png", ArchiveSpec::png(10_000, vec![0, 7_421], 512)),
            (
                "jpeg",
                ArchiveSpec {
                    filler: 0,
                    ..ArchiveSpec::gate(10_000, vec![0, 7_421])
                },
            ),
        ] {
            let archive = build(&dir.path().join(format!("{label}.zip")), &spec).unwrap();
            assert!(archive.directory.size > SMALL_DIRECTORY_BYTES);
            let target = archive.targets[1];

            let seek = distant_seek(&archive, LinkProfile::SHARE_40MS_20MIB, target).unwrap();
            assert_eq!(seek.open.reads, 3, "{label}");
            // The end record's span holds the directory's tail; one window finds the page.
            assert_eq!(seek.directory.reads, 1, "{label}: {:?}", seek.directory);
            assert!(seek.directory.bytes <= 64 << 10, "{label}");
            assert_eq!(seek.preview_edge, spec.edge.min(1024), "{label}");
            assert!(seek.link_time() <= FIRST_PREVIEW_P95, "{label}");

            // The same pixels as the page of a finished listing.
            let mut listed =
                Book::open_zip(&archive.path, stills(), &ZipOptions::default()).unwrap();
            listed.finish_listing().unwrap();
            let request = listed.order().request(target.ordinal).unwrap();
            let cancelled = Arc::new(AtomicBool::new(false));
            let expected =
                decode_as_the_reader(&listed.page_decode(request).unwrap(), &cancelled).unwrap();
            let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
            let book =
                Book::open_zip(&archive.path, stills(), &shaped(&link, REMOTE_READ)).unwrap();
            let page = book
                .seek_page(archive.member_name(target).as_bytes(), 0)
                .unwrap()
                .unwrap();
            let actual = decode_as_the_reader(&page, &cancelled).unwrap();
            assert_eq!(actual.frame, expected.frame, "{label}");
        }
    }
}
