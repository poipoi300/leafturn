//! A mount that stops answering, through the reader's own decode loop.
//!
//! The scenario of the remote-ZIP spike's blocked mount, with the real book,
//! the real still-image service and the real reader window: a read stuck in
//! the mount is quarantined, the reader says so and offers a retry, a book on
//! a disk opens meanwhile, the late result is dropped, and a retry reads the
//! page through a source of its own once the mount answers.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

use gpui_kit::{TestAppContext, VisualTestContext, WindowHandle};
use lt_format_host::source::Medium;
use lt_sched::still::MAX_BLOCKED_PER_DEVICE;
use lt_source::{ByteSource, FileSource, SeekClass};
use lt_ui::reader::{MOUNT_BLOCKED_NOTICE, MountPolicy, ReaderView};

use super::*;

#[derive(Debug, Default)]
struct GateState {
    /// Reads still to hold: the next ones to arrive wait for [`Gate::release`].
    hold: usize,
    freed: bool,
    /// Reads that reached the mount, held or not.
    reads: usize,
    /// Reads waiting at the gate now.
    held: usize,
    /// Reads that were held and have since been let through.
    released: usize,
}

/// The mount: the reads it holds never return until it releases them, whatever
/// the reader asks, as a kernel read stuck on a dead server does. Reads that
/// arrive after those pass, as a mount that came back answers a new connection.
#[derive(Debug, Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

impl Gate {
    fn answering() -> Arc<Self> {
        Arc::default()
    }

    /// Makes the next `reads` reads wait.
    fn hold_next(&self, reads: usize) {
        self.state.lock().unwrap().hold = reads;
    }

    /// Lets the held reads return.
    fn release(&self) {
        self.state.lock().unwrap().freed = true;
        self.changed.notify_all();
    }

    fn counts(&self) -> (usize, usize, usize) {
        let state = self.state.lock().unwrap();
        (state.reads, state.held, state.released)
    }

    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.reads += 1;
        if state.hold == 0 {
            return;
        }
        state.hold -= 1;
        state.held += 1;
        while !state.freed {
            state = self.changed.wait(state).unwrap();
        }
        state.held -= 1;
        state.released += 1;
    }
}

/// A file on a mount where distant reads cost round trips, behind the gate.
struct Mounted {
    inner: FileSource,
    gate: Arc<Gate>,
}

impl ByteSource for Mounted {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.gate.pass();
        self.inner.read_at(offset, buf)
    }

    fn seek_class(&self) -> SeekClass {
        SeekClass::Sequential
    }
}

/// The reader's launch, with the book called `remote.cbz` read through the
/// gate and nothing prefetched, so the only reads are the ones a test makes.
fn launch(remote: &Path, gate: &Arc<Gate>) -> ReaderLaunch {
    let args = super::super::arguments()
        .try_get_matches_from(["lt-app".as_ref(), remote.as_os_str()])
        .unwrap();
    let mut launch = ReaderLaunch::from_args(&args).unwrap();
    let gate = Arc::clone(gate);
    launch.book.zip.medium = Some(Medium::new(move |path| {
        let inner = FileSource::open(path)?;
        if path.file_name().is_some_and(|name| name == "remote.cbz") {
            Ok(Arc::new(Mounted {
                inner,
                gate: Arc::clone(&gate),
            }) as Arc<dyn ByteSource>)
        } else {
            Ok(Arc::new(inner))
        }
    }));
    launch.book.decode.prefetch = 0;
    launch
}

fn copy_sample(to: &Path) -> PathBuf {
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz"),
        to,
    )
    .unwrap();
    to.to_path_buf()
}

/// Runs the app and its windows until `done`, advancing the clock the
/// service's watchdog looks at.
#[track_caller]
fn settle(
    app: &mut TestAppContext,
    window: WindowHandle<ReaderView>,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        app.executor().advance_clock(Duration::from_millis(1));
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        if done(app) {
            return;
        }
        if Instant::now() >= deadline {
            let status = status(app, window);
            let title = title(app, window);
            panic!("the reader did not settle: {status:?} {title:?}");
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn status(app: &mut TestAppContext, window: WindowHandle<ReaderView>) -> Option<String> {
    app.update(|cx| {
        window
            .update(cx, |view, _, _| view.status_message().map(str::to_owned))
            .unwrap()
    })
}

fn title(app: &TestAppContext, window: WindowHandle<ReaderView>) -> String {
    VisualTestContext::from_window(window.into(), app)
        .window_title()
        .unwrap()
}

/// Opens `path` and runs until its first page is on screen.
fn open_book(
    app: &mut TestAppContext,
    launch: &ReaderLaunch,
    path: &Path,
) -> WindowHandle<ReaderView> {
    let window = app
        .update(|cx| super::super::open_window(path.to_path_buf(), launch.clone(), cx))
        .unwrap();
    settle(app, window, |app| {
        status(app, window).is_none() && title(app, window).contains(" — page 10.png")
    });
    window
}

fn start(app: &mut TestAppContext, launch: &ReaderLaunch, policy: MountPolicy) {
    app.update(|cx| {
        launch.bind_open(cx);
        ReaderView::start_decode_service(cx, launch.book.decode, policy);
    });
}

/// Whether the reader tells the user, about `page`, that the mount is blocked.
fn notice(app: &mut TestAppContext, window: WindowHandle<ReaderView>, page: u32) -> bool {
    status(app, window).is_some_and(|status| {
        status.starts_with(&format!("Page {page} — ")) && status.contains(MOUNT_BLOCKED_NOTICE)
    })
}

/// A mount that never answers while its page is still wanted ends the wait
/// with the recoverable notice, bounds the workers it holds, lets a disk book
/// open at once, recovers on a retry, and drops the stuck read's late result.
#[test]
fn a_mount_that_stops_answering_is_quarantined_and_a_retry_recovers() {
    let directory = tempfile::tempdir().unwrap();
    let remote = copy_sample(&directory.path().join("remote.cbz"));
    let gate = Gate::answering();
    let launch = launch(&remote, &gate);
    let mut app = TestAppContext::single();
    // A healthy read takes microseconds, so no wait here is long enough to
    // call a mount blocked unless the mount is.
    start(
        &mut app,
        &launch,
        MountPolicy {
            cancel_grace: Duration::ZERO,
            stall_limit: Duration::from_secs(1),
            poll: Duration::from_millis(1),
        },
    );
    let window = open_book(&mut app, &launch, &remote);

    // The mount stops answering as the reader turns to a page behind it.
    gate.hold_next(1);
    app.simulate_keystrokes(window.into(), "pagedown");
    settle(&mut app, window, |app| notice(app, window, 2));
    let (reads, held, _) = gate.counts();
    assert_eq!(held, 1, "the read is stuck in the mount");
    assert!(held <= MAX_BLOCKED_PER_DEVICE, "stuck workers are bounded");

    // Further demand for the mount is refused, not started behind the stuck read.
    app.simulate_keystrokes(window.into(), "pagedown");
    settle(&mut app, window, |app| notice(app, window, 3));
    assert_eq!(gate.counts().0, reads, "no worker started on the mount");

    // A book on a disk of its own opens meanwhile. The mount stays quarantined.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt as _;
        let shm = tempfile::tempdir_in("/dev/shm").unwrap();
        let local = copy_sample(&shm.path().join("local.cbz"));
        if std::fs::metadata(&local).unwrap().dev() == std::fs::metadata(&remote).unwrap().dev() {
            eprintln!("The scratch directories share a disk: no book to open elsewhere");
        } else {
            let other = open_book(&mut app, &launch, &local);
            assert!(status(&mut app, other).is_none());
            assert!(
                notice(&mut app, window, 3),
                "the mount is still quarantined"
            );
        }
    }

    // The mount answers new reads, but the stuck one never returned, so the
    // mount stays closed until the user retries: reload reopens it and reads
    // the book through a source and a watch of its own.
    app.update(|cx| launch.reload(window, cx));
    settle(&mut app, window, |app| {
        status(app, window).is_none() && title(app, window).contains(" — 3/3 — ")
    });
    assert!(gate.counts().0 > reads, "the retry read the mount");

    // The stuck read finally returns. Its result is dropped, not shown in
    // place of the page the retry made.
    gate.release();
    settle(&mut app, window, |_| gate.counts().1 == 0);
    assert_eq!(gate.counts().2, 1, "the stuck read came back");
    for _ in 0..20 {
        settle(&mut app, window, |_| true);
    }
    assert!(status(&mut app, window).is_none());
    assert!(title(&app, window).contains(" — 3/3 — "));
}

/// A read still stuck after the reader moved on, with nobody to tell, is
/// quarantined once the grace passes; the page the reader moved to is the one
/// that is refused.
#[test]
fn a_cancelled_read_stuck_in_a_mount_is_quarantined_after_the_grace() {
    let directory = tempfile::tempdir().unwrap();
    let remote = copy_sample(&directory.path().join("remote.cbz"));
    let gate = Gate::answering();
    let launch = launch(&remote, &gate);
    let mut app = TestAppContext::single();
    // Only a cancelled read is ever called stuck: nothing is timed.
    start(
        &mut app,
        &launch,
        MountPolicy {
            cancel_grace: Duration::ZERO,
            stall_limit: Duration::from_secs(3600),
            poll: Duration::from_millis(1),
        },
    );
    let window = open_book(&mut app, &launch, &remote);

    gate.hold_next(1);
    app.simulate_keystrokes(window.into(), "pagedown");
    settle(&mut app, window, |_| gate.counts().1 == 1);
    assert!(
        status(&mut app, window).is_none(),
        "the page is still wanted"
    );

    // The reader moves on while the read is stuck.
    app.simulate_keystrokes(window.into(), "pagedown");
    settle(&mut app, window, |app| notice(app, window, 3));
    let (reads, held, _) = gate.counts();
    assert!(held == 1 && held <= MAX_BLOCKED_PER_DEVICE);

    // The stuck read returns late and changes nothing.
    gate.release();
    settle(&mut app, window, |_| gate.counts().1 == 0);
    assert_eq!(gate.counts().2, 1);
    assert_eq!(gate.counts().0, reads, "no read followed the stuck one");
    for _ in 0..20 {
        settle(&mut app, window, |_| true);
    }
    assert!(
        notice(&mut app, window, 3),
        "a late result replaced the notice"
    );
}
