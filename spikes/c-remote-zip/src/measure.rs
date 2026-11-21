//! One distant seek through the product ZIP path, on a medium that is modelled or real.

use crate::fixture::{Archive, Target};
use lt_format_api::ProviderError;
use lt_format_host::{
    book::{Book, BookError, DecodeBudget, DecodeQuality, ZipOptions},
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
            provider: Box::new(lt_png::PngProvider::default()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .expect("an empty registry takes the PNG provider");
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

/// A cold open of a remote ZIP followed by a jump to a distant page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seek {
    /// The page jumped to.
    pub target: Target,
    /// Opening the book: end record and the first rows.
    pub open: Phase,
    /// Reading the rest of the directory so the page can be found.
    pub directory: Phase,
    /// Fetching the page's member.
    pub member: Phase,
    /// Wall-clock decode of the preview, which the link does not model.
    pub decode_cpu: Duration,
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

    /// Time to the first preview: link time plus decode.
    #[must_use]
    pub fn first_preview(&self) -> Duration {
        self.link_time() + self.decode_cpu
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

/// Opens `archive` cold on a link and decodes the preview of `target`.
///
/// # Errors
///
/// Any book or decode failure.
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
    let mut book = Book::open_zip(&archive.path, stills(), &options)?;
    let open = phase(&link, &mut mark);
    book.finish_listing()?;
    let directory = phase(&link, &mut mark);
    let request = book
        .order()
        .request(target.ordinal)
        .ok_or(BookError::Empty)?;
    let page = book.page_decode(request)?;
    let mut decoder = stills();
    let started = Instant::now();
    page.decode(
        &mut decoder,
        DecodeQuality::Preview,
        DecodeBudget::default(),
        Arc::new(AtomicBool::new(false)),
    )?;
    let decode_cpu = started.elapsed();
    let member = phase(&link, &mut mark);
    Ok(Seek {
        target,
        open,
        directory,
        member,
        decode_cpu,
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
    let outcome = page.decode(
        &mut stills(),
        DecodeQuality::Preview,
        DecodeBudget::default(),
        Arc::clone(&cancelled),
    );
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
    /// Whether the OS page cache for the file was dropped first.
    pub evicted: bool,
    /// Bytes the reader asked the file for.
    pub bytes: u64,
    /// Wall-clock time from open to the first preview.
    pub elapsed: Duration,
}

/// Asks the OS to drop the file's cached pages. Only Linux offers this
/// without privileges, and a file on tmpfs has nothing to drop.
#[must_use]
pub fn evict_cache(path: &std::path::Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::File::open(path).is_ok_and(|file| {
            rustix::fs::fadvise(&file, 0, None, rustix::fs::Advice::DontNeed).is_ok()
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

/// Opens `archive` and decodes the preview of `target` from the file itself,
/// metering the bytes read.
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
    let mut book = Book::open_zip(&archive.path, stills(), &options)?;
    book.finish_listing()?;
    let request = book
        .order()
        .request(target.ordinal)
        .ok_or(BookError::Empty)?;
    book.page_decode(request)?.decode(
        &mut stills(),
        DecodeQuality::Preview,
        DecodeBudget::default(),
        Arc::new(AtomicBool::new(false)),
    )?;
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
        let spec = ArchiveSpec {
            entries,
            targets: vec![entries - 3],
            edge,
        };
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
        assert!(seek.open.reads > 0 && seek.directory.reads > 0 && seek.member.reads > 0);
        assert!(seek.member.bytes > 0 && seek.member.bytes <= seek.target.member_span);
        assert!(seek.link_time() >= Duration::from_millis(40) * 3);
        assert!(seek.first_preview() >= seek.link_time());
        assert_eq!(
            seek.byte_allowance(&archive),
            seek.target.member_span + archive.directory.size + SLACK_BYTES
        );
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
    fn percentiles_use_nearest_rank() {
        let samples = [5, 1, 4, 2, 3, 9, 8, 7, 6, 10];
        assert_eq!(percentile(&samples, 50), 5);
        assert_eq!(percentile(&samples, 95), 10);
        assert_eq!(percentile(&samples, 0), 1);
    }
}
