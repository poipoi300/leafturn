//! A mount that stops answering, driven through the scheduler and the product decode path.
//!
//! Three sources stand for the three ways a read can wait: a *held* source
//! that notices a cancellation while it waits (an interruptible mount), a
//! *hung* source that waits until the harness lets it go whatever happens
//! (an uninterruptible one), and a real *kernel* read on a socket nobody
//! writes to, which no flag can wake.

use crate::{fixture::Archive, measure::stills};
use lt_format_host::book::{Book, BookError, DecodeBudget, DecodeQuality, ZipOptions};
use lt_format_host::source::Medium;
use lt_sched::still::{
    Bytes, Demand, Device, Group, Limits, Scheduler, Subscriber, Subscription, Work,
};
use lt_source::{
    ByteSource, Cancelled, FileSource, LinkProfile, ReadWatch, SeekClass, WatchedSource,
};
use std::{
    io,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// A door that reads wait at while it is shut.
#[derive(Debug, Default)]
pub struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct GateState {
    shut: bool,
    interrupted: bool,
}

impl Gate {
    /// An open gate.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Makes later reads wait.
    pub fn shut(&self) {
        self.state.lock().expect("gate").shut = true;
    }

    /// Lets every waiting and later read through.
    pub fn open(&self) {
        self.state.lock().expect("gate").shut = false;
        self.changed.notify_all();
    }

    /// Wakes interruptible reads with a cancellation, as a signal wakes a
    /// read the kernel can interrupt.
    pub fn interrupt(&self) {
        self.state.lock().expect("gate").interrupted = true;
        self.changed.notify_all();
    }

    fn pass(&self, interruptible: bool) -> io::Result<()> {
        let mut state = self.state.lock().expect("gate");
        while state.shut {
            if interruptible && state.interrupted {
                return Err(io::Error::other(Cancelled));
            }
            state = self.changed.wait(state).expect("gate");
        }
        Ok(())
    }
}

/// Holds reads at a [`Gate`], then reads `inner`.
pub struct GatedSource<S> {
    inner: S,
    gate: Arc<Gate>,
    interruptible: bool,
}

impl<S: ByteSource> ByteSource for GatedSource<S> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.gate.pass(self.interruptible)?;
        self.inner.read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        SeekClass::Sequential
    }
}

/// Which wait the mount imposes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// The read notices a cancellation while it waits.
    Held,
    /// The read waits until released, ignoring cancellation.
    Hung,
    /// The read blocks in the kernel on a socket, ignoring everything.
    Kernel,
}

impl Wait {
    /// A short name for tables.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Held => "interruptible",
            Self::Hung => "uninterruptible (gate)",
            Self::Kernel => "kernel-blocked (socket read)",
        }
    }
}

#[cfg(unix)]
type Peer = Arc<std::os::unix::net::UnixStream>;
#[cfg(not(unix))]
type Peer = Arc<()>;

/// A medium whose reads wait as `wait` says, reported to `watch`.
fn medium(
    wait: Wait,
    gate: &Arc<Gate>,
    watch: &Arc<ReadWatch>,
    armed: &Arc<AtomicBool>,
    peer: Option<Peer>,
) -> Medium {
    let (gate, watch, armed) = (Arc::clone(gate), Arc::clone(watch), Arc::clone(armed));
    Medium::new(move |path| {
        let local = lt_source::ShapedSource::new(
            FileSource::open(path)?,
            lt_source::Link::new(LinkProfile::LOCAL),
        );
        let _ = (&armed, &peer);
        let inner: Arc<dyn ByteSource> = match wait {
            Wait::Held | Wait::Hung => Arc::new(GatedSource {
                inner: local,
                gate: Arc::clone(&gate),
                interruptible: wait == Wait::Held,
            }),
            #[cfg(unix)]
            Wait::Kernel => Arc::new(socket::SocketSource {
                inner: local,
                stream: peer
                    .as_ref()
                    .expect("kernel wait has a socket")
                    .try_clone()?,
                armed: Arc::clone(&armed),
            }),
            #[cfg(not(unix))]
            Wait::Kernel => unreachable!("no socket pair on this platform"),
        };
        Ok(Arc::new(WatchedSource::new(inner, Arc::clone(&watch))) as Arc<dyn ByteSource>)
    })
}

/// Opens the book through `options` and decodes one preview of its target page.
fn decodes(archive: &Archive, options: &ZipOptions) -> bool {
    let Ok(mut book) = Book::open_zip(&archive.path, stills(), options) else {
        return false;
    };
    if book.finish_listing().is_err() {
        return false;
    }
    book.order()
        .request(archive.targets[0].ordinal)
        .and_then(|request| book.page_decode(request).ok())
        .is_some_and(|page| {
            page.decode(
                &mut stills(),
                DecodeQuality::Preview,
                DecodeBudget::default(),
                Arc::new(AtomicBool::new(false)),
            )
            .is_ok()
        })
}

/// What the harness holds to end a wait.
enum Release {
    Gate(Arc<Gate>),
    #[cfg(unix)]
    Socket(std::os::unix::net::UnixStream),
}

#[cfg(unix)]
mod socket {
    use super::*;
    use std::io::Read as _;
    use std::os::unix::net::UnixStream;

    /// Blocks every read in `read(2)` on a socket whose peer says nothing,
    /// once armed. Shutting the peer down ends every wait at once.
    pub struct SocketSource<S> {
        pub inner: S,
        pub stream: UnixStream,
        pub armed: Arc<AtomicBool>,
    }

    impl<S: ByteSource> ByteSource for SocketSource<S> {
        fn len(&self) -> Option<u64> {
            self.inner.len()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            if self.armed.load(Ordering::Acquire) {
                // A read of end-of-file means the peer closed: the mount answered at last.
                let _closed = (&self.stream).read(&mut [0_u8; 1])? == 0;
            }
            self.inner.read_at(offset, buf)
        }

        fn seek_class(&self) -> SeekClass {
            SeekClass::Sequential
        }
    }
}

/// What a blocked mount did to the scheduler and the reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockedRun {
    /// The wait imposed.
    pub wait: Wait,
    /// Whether the reader still wanted the page when the mount was declared
    /// blocked, or had already moved on.
    pub wanted: bool,
    /// Subscribers handed the recoverable failure with the quarantine.
    pub subscribers_failed: usize,
    /// Whether the decode stopped before the harness released the mount.
    pub stopped_while_blocked: bool,
    /// Whether the mount was quarantined.
    pub quarantined: bool,
    /// Real time from the cancel to the quarantine decision, which is at least the grace.
    pub quarantine_after: Option<Duration>,
    /// Whether foreground work on another device ran while the mount was stuck.
    pub foreground_elsewhere_ran: bool,
    /// Whether demand for the stuck mount was refused at once.
    pub mount_demand_refused: bool,
    /// Whether any result of a stuck execution reached the cache or a subscriber.
    pub stale_publish: bool,
    /// Whether the stuck decodes ended with the recoverable blocked-mount error.
    pub recoverable_error: bool,
    /// Whether the mount took work again after its workers returned.
    pub recovered: bool,
}

type Task = Arc<dyn Fn(Arc<AtomicBool>) -> Result<(), BookError> + Send + Sync>;
type Table = Scheduler<u32, Task, u32>;

fn demand() -> Demand<u32> {
    Demand {
        group: Group::VisiblePreview,
        deadline: Duration::ZERO,
        earliest: Duration::ZERO,
        after: Vec::new(),
        distance: 0,
    }
}

fn work(task: Task, device: Device) -> Work<Task> {
    Work {
        data: task,
        device,
        service: 0,
        cpu: 1,
        bytes: Bytes {
            input: 1 << 20,
            scratch: 1 << 20,
            output: 1 << 20,
        },
    }
}

/// Drives one decode of a distant page on a mount that stops answering.
///
/// `grace` is how long a read may run before the watchdog calls the mount
/// blocked: counted from the reader's move when it has moved on, from the
/// start of the read when `wanted` keeps the page on screen. The harness
/// measures it in real time; tests pass zero. An interruptible wait always
/// has the reader move on, since nothing else would end it.
///
/// # Panics
///
/// If the book cannot be opened or a scheduler transition the scenario
/// relies on is refused.
#[must_use]
pub fn blocked_mount(archive: &Archive, wait: Wait, grace: Duration, wanted: bool) -> BlockedRun {
    let wanted = wanted && wait != Wait::Held;
    let gate = Gate::new();
    let watch = ReadWatch::new();
    let armed = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    let (peer, release) = if wait == Wait::Kernel {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        (Some(Arc::new(ours)), Release::Socket(theirs))
    } else {
        (None, Release::Gate(Arc::clone(&gate)))
    };
    #[cfg(not(unix))]
    let (peer, release) = (None, Release::Gate(Arc::clone(&gate)));
    let options_for = |watch: &Arc<ReadWatch>| ZipOptions {
        medium: Some(medium(wait, &gate, watch, &armed, peer.clone())),
        ..ZipOptions::default()
    };
    let options = options_for(&watch);
    let target = archive.targets[0];
    let mut book = Book::open_zip(&archive.path, stills(), &options).expect("book opens");
    book.finish_listing().expect("directory reads");
    let request = book.order().request(target.ordinal).expect("page exists");
    let page = Arc::new(book.page_decode(request).expect("page capability"));
    assert!(page.serial(), "a ZIP on a sequential mount is serial");
    let mount = Device::Serial(page.root().stamp.id.map_or(0, |id| id.volume));

    let decode: Task = {
        let page = Arc::clone(&page);
        Arc::new(move |cancelled| {
            page.decode(
                &mut stills(),
                DecodeQuality::Preview,
                DecodeBudget::default(),
                cancelled,
            )
            .map(|_| ())
        })
    };
    let (done, results) = mpsc::channel();
    let start = |task: Task, cancelled: Arc<AtomicBool>| {
        let done = done.clone();
        std::thread::spawn(move || {
            let _ = done.send(task(cancelled));
        });
    };
    let wait_until_blocked = || {
        while watch.blocked_for(Instant::now()).is_none() {
            std::thread::yield_now();
        }
    };

    let mut table = Table::new(Limits {
        workers: 2,
        ..Limits::default()
    });
    let reader = Subscriber { owner: 1, epoch: 0 };
    table.advance(reader);
    let mut run = BlockedRun {
        wait,
        wanted,
        subscribers_failed: 0,
        stopped_while_blocked: false,
        quarantined: false,
        quarantine_after: None,
        foreground_elsewhere_ran: false,
        mount_demand_refused: false,
        stale_publish: false,
        recoverable_error: true,
        recovered: false,
    };

    armed.store(true, Ordering::Release);
    gate.shut();
    assert!(matches!(
        table.subscribe(reader, 1, demand(), work(Arc::clone(&decode), mount)),
        Subscription::Waiting
    ));
    let first = table
        .dispatch(Duration::ZERO)
        .expect("the mount has a slot");
    start(Arc::clone(&decode), Arc::clone(&first.cancelled));
    wait_until_blocked();

    // The reader moves on while the read is in flight, or stays.
    let moved = if wanted {
        reader
    } else {
        let moved = Subscriber { owner: 1, epoch: 1 };
        table.advance(moved);
        assert!(first.cancelled.load(Ordering::Acquire));
        moved
    };
    let cancelled_at = Instant::now();
    if wait == Wait::Held {
        gate.interrupt();
        let outcome = results.recv().expect("the worker returns");
        run.stopped_while_blocked = true;
        run.recoverable_error = outcome.is_err_and(|error| error.is_mount_blocked());
        run.stale_publish = table
            .complete(first.attempt, Duration::ZERO, Some((1, 1)))
            .is_some();
        gate.open();
        run.recovered =
            !table.is_quarantined(mount) && decodes(archive, &options_for(&ReadWatch::new()));
        return run;
    }

    // The grace counts from the cancel when the reader moved on, and from
    // the start of the read when the page is still wanted; the reported time
    // is on the same clock.
    let stalled = || {
        if wanted {
            watch.blocked_for(Instant::now())
        } else {
            watch
                .blocked_for(Instant::now())
                .map(|_| cancelled_at.elapsed())
        }
    };
    while stalled().is_some_and(|stuck| stuck < grace) {
        std::thread::yield_now();
    }
    run.stopped_while_blocked = results.try_recv().is_ok();
    run.quarantine_after = stalled().or(Some(cancelled_at.elapsed()));
    watch.abandon();
    let blocked = table.quarantine(first.attempt);
    run.quarantined = blocked.is_some();
    run.subscribers_failed = blocked.map_or(0, |blocked| blocked.subscribers.len());

    // Foreground work elsewhere is not held up: the same page, read from the
    // disk itself, is decoded on the other worker while the mount is stuck.
    let elsewhere = {
        let mut book = Book::open_zip(&archive.path, stills(), &ZipOptions::default())
            .expect("the disk copy opens");
        book.finish_listing().expect("the disk copy lists");
        let request = book.order().request(target.ordinal).expect("page exists");
        let page = book.page_decode(request).expect("page capability");
        // The scheduler is told this is a different device, whatever the
        // filesystem under the scratch directory is.
        let task: Task = Arc::new(move |cancelled| {
            page.decode(
                &mut stills(),
                DecodeQuality::Preview,
                DecodeBudget::default(),
                cancelled,
            )
            .map(|_| ())
        });
        task
    };
    table.subscribe(
        moved,
        2,
        demand(),
        work(Arc::clone(&elsewhere), Device::Local(u64::MAX)),
    );
    if let Some(local) = table.dispatch(Duration::ZERO) {
        let decoded = (local.data)(Arc::clone(&local.cancelled)).is_ok();
        run.foreground_elsewhere_ran = local.key == 2
            && decoded
            && table
                .complete(local.attempt, Duration::ZERO, Some((2, 1)))
                .is_some();
    }

    // Demand for the stuck mount is refused, not queued behind the read.
    table.subscribe(moved, 3, demand(), work(Arc::clone(&decode), mount));
    run.mount_demand_refused =
        table.dispatch(Duration::ZERO).is_none() && table.reject_quarantined().is_some();

    // The mount answers: the stuck worker returns and its result is dropped.
    match release {
        Release::Gate(gate) => gate.open(),
        #[cfg(unix)]
        Release::Socket(theirs) => {
            theirs
                .shutdown(std::net::Shutdown::Both)
                .expect("socket closes");
        }
    }
    let outcome = results.recv().expect("the stuck worker returns");
    run.recoverable_error = outcome.is_err_and(|error| error.is_mount_blocked());
    run.stale_publish = table
        .complete(first.attempt, Duration::ZERO, Some((1, 1)))
        .is_some();
    run.recovered = !table.is_quarantined(mount)
        && table.blocked_workers() == 0
        && decodes(archive, &options_for(&ReadWatch::new()));
    run
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{ArchiveSpec, build};

    fn archive(dir: &std::path::Path) -> Archive {
        let spec = ArchiveSpec::png(200, vec![150], 256);
        build(&dir.join("a.zip"), &spec).unwrap()
    }

    fn assert_quarantined(run: &BlockedRun) {
        assert!(!run.stopped_while_blocked, "the read ignored the cancel");
        assert!(run.quarantined);
        assert!(run.foreground_elsewhere_ran);
        assert!(run.mount_demand_refused);
        assert!(!run.stale_publish);
        assert!(run.recovered);
    }

    #[test]
    fn an_interruptible_mount_stops_at_the_cancel_without_a_quarantine() {
        let dir = tempfile::tempdir().unwrap();
        let run = blocked_mount(&archive(dir.path()), Wait::Held, Duration::ZERO, true);
        assert!(!run.wanted, "an interruptible wait is always cancelled");
        assert!(run.stopped_while_blocked);
        assert!(!run.quarantined && !run.stale_publish);
        assert!(!run.recoverable_error, "an interruption is a cancellation");
        assert!(run.recovered);
    }

    #[test]
    fn a_wanted_page_on_a_hung_mount_fails_recoverably_and_the_late_result_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let run = blocked_mount(&archive(dir.path()), Wait::Hung, Duration::ZERO, true);
        assert_quarantined(&run);
        assert_eq!(run.subscribers_failed, 1);
        assert!(run.recoverable_error);
    }

    #[test]
    fn a_cancelled_page_on_a_hung_mount_is_quarantined_with_nobody_to_tell() {
        let dir = tempfile::tempdir().unwrap();
        let run = blocked_mount(&archive(dir.path()), Wait::Hung, Duration::ZERO, false);
        assert_quarantined(&run);
        assert_eq!(run.subscribers_failed, 0);
        assert!(!run.recoverable_error, "the worker saw the cancel first");
    }

    #[cfg(unix)]
    #[test]
    fn a_read_blocked_in_the_kernel_is_handled_the_same_way() {
        let dir = tempfile::tempdir().unwrap();
        for wanted in [true, false] {
            let run = blocked_mount(&archive(dir.path()), Wait::Kernel, Duration::ZERO, wanted);
            assert_quarantined(&run);
            assert_eq!(run.recoverable_error, wanted);
        }
    }

    #[test]
    fn waits_have_table_labels() {
        for wait in [Wait::Held, Wait::Hung, Wait::Kernel] {
            assert!(!wait.label().is_empty());
        }
    }
}
