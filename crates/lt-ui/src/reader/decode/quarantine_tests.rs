//! The decode service's watchdog over reads that a mount stopped answering.
//!
//! A [`Mount`] stands for the mount: its reads wait at a gate until the test
//! opens it, whatever the worker is asked, as a kernel read does. The service
//! runs under a policy the test chooses, so no case waits for a real grace.

use std::{
    sync::{Condvar, Mutex},
    thread,
    time::Instant,
};

use gpui_kit::TestApp;
use lt_core::locator::{DecodeMember, FileStamp, RootLocator};
use lt_core::pyramid::TileGrid;
use lt_sched::still::MAX_BLOCKED_PER_DEVICE;

use super::*;
use crate::reader::tests::picture;

#[derive(Debug, Default)]
struct MountState {
    shut: bool,
    reading: Option<Instant>,
    starts: usize,
    abandoned: bool,
}

/// A mount whose reads wait while it is shut.
#[derive(Debug, Default)]
struct Mount {
    state: Mutex<MountState>,
    changed: Condvar,
}

impl Mount {
    fn shut() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(MountState {
                shut: true,
                ..MountState::default()
            }),
            changed: Condvar::new(),
        })
    }

    /// A mount that answers.
    fn answering() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn open(&self) {
        self.state.lock().unwrap().shut = false;
        self.changed.notify_all();
    }

    /// One read. A shut mount holds it in flight to the watchdog until the
    /// mount answers; an answering mount returns at once, so never in flight
    /// when the watchdog looks.
    fn read(&self) {
        let mut state = self.state.lock().unwrap();
        state.starts += 1;
        if !state.shut {
            return;
        }
        state.reading = Some(Instant::now());
        while state.shut {
            state = self.changed.wait(state).unwrap();
        }
        state.reading = None;
    }

    fn starts(&self) -> usize {
        self.state.lock().unwrap().starts
    }

    fn abandoned(&self) -> bool {
        self.state.lock().unwrap().abandoned
    }
}

impl ReadGuard for Mount {
    fn stalled_for(&self, now: Instant) -> Option<Duration> {
        let reading = self.state.lock().unwrap().reading?;
        Some(now.saturating_duration_since(reading))
    }

    fn abandon(&self) {
        self.state.lock().unwrap().abandoned = true;
    }
}

const MOUNT: Device = Device::Serial(7);
const DISK: Device = Device::Local(1);

/// A page read through `mount`, on the read bucket `device`.
fn page(mount: &Arc<Mount>, index: usize, device: Device) -> DecodeJob {
    let read = Arc::clone(mount);
    DecodeJob {
        key: DecodeKey {
            source: RootLocator {
                path: "mount book".into(),
                stamp: FileStamp {
                    id: None,
                    links: None,
                    size: 1,
                    modified: None,
                    changed: None,
                },
            },
            member: Some(DecodeMember::ZipSlot(index as u64)),
            provider: "test@1".into(),
            name: format!("page {index}").into(),
            quality: Quality::Preview,
        },
        work: Work {
            data: Arc::new(move |_| {
                read.read();
                Ok(DecodeOutput {
                    page: picture(index, 24, 32),
                    bytes: 0,
                    display_size: (24.0, 32.0),
                    detail: None,
                })
            }),
            device,
            service: 0,
            cpu: 1,
            bytes: Bytes {
                input: 1,
                scratch: 1,
                output: TileGrid::DEFAULT.sprite_bytes(),
            },
        },
        guard: Some(Arc::clone(mount) as Arc<dyn ReadGuard>),
    }
}

fn fetch(job: DecodeJob) -> Fetch {
    Fetch {
        job,
        demand: Demand {
            group: Group::VisiblePreview,
            deadline: Duration::ZERO,
            earliest: Duration::ZERO,
            after: Vec::new(),
            distance: 0,
        },
    }
}

/// A policy with no patience to wait out, or none to lose.
fn policy(cancel_grace: Duration, stall_limit: Duration) -> MountPolicy {
    MountPolicy {
        cancel_grace,
        stall_limit,
        poll: Duration::from_millis(1),
    }
}

const NEVER: Duration = Duration::from_secs(3600);

fn start(app: &mut TestApp, policy: MountPolicy) -> Client {
    let limits = Limits {
        workers: 2,
        prefetch: 0,
        ..Limits::default()
    };
    app.update(|cx| DecodeService::start(cx, limits, policy))
        .client()
}

/// Runs the service until `done`, looking at the reads in flight on the
/// service's clock, which the test advances.
fn settle(app: &mut TestApp, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "the service did not settle");
        app.advance_clock(Duration::from_millis(1));
        app.run_until_parked();
        thread::sleep(Duration::from_millis(1));
    }
}

/// The next reply, running the service until it comes.
fn next(app: &mut TestApp, client: &Client) -> Ready {
    let mut reply = None;
    settle(app, || {
        reply = client.ready.try_recv().ok();
        reply.is_some()
    });
    reply.unwrap()
}

fn assert_quiet(app: &mut TestApp, client: &Client) {
    for _ in 0..20 {
        app.advance_clock(Duration::from_millis(1));
        app.run_until_parked();
        thread::sleep(Duration::from_millis(1));
    }
    assert!(client.ready.try_recv().is_err(), "an unexpected reply");
}

fn blocked(ready: &Ready) -> bool {
    matches!(ready.value, Err(DecodeFailure::Blocked))
}

#[test]
fn a_read_still_stuck_after_its_demand_is_cancelled_quarantines_the_mount() {
    let mut app = TestApp::new();
    let client = start(&mut app, policy(Duration::ZERO, NEVER));
    let mount = Mount::shut();
    client.submit(1, true, vec![fetch(page(&mount, 0, MOUNT))]);
    settle(&mut app, || mount.starts() == 1);

    // The reader moves on to a page on the disk, which is not held up.
    let disk = Mount::answering();
    client.submit(2, true, vec![fetch(page(&disk, 1, DISK))]);
    let elsewhere = next(&mut app, &client);
    assert_eq!(elsewhere.epoch, 2);
    assert!(elsewhere.value.is_ok(), "the disk waited for the mount");
    assert!(mount.abandoned(), "the stuck read was abandoned");

    // The mount is quarantined: demand for it is refused at once, with the
    // notice, and no second read is started behind the stuck one.
    client.submit(3, true, vec![fetch(page(&mount, 2, MOUNT))]);
    let refused = next(&mut app, &client);
    assert_eq!(refused.epoch, 3);
    assert!(blocked(&refused));
    assert_eq!(mount.starts(), 1);

    // The mount answers: the stuck worker returns and its result is dropped.
    mount.open();
    assert_quiet(&mut app, &client);
}

#[test]
fn a_wanted_read_past_the_stall_limit_fails_its_page_with_the_notice() {
    let mut app = TestApp::new();
    let client = start(&mut app, policy(NEVER, Duration::ZERO));
    let mount = Mount::shut();
    client.submit(1, true, vec![fetch(page(&mount, 0, MOUNT))]);
    let reply = next(&mut app, &client);
    assert_eq!(reply.epoch, 1);
    assert!(blocked(&reply));
    assert!(mount.abandoned());
    assert_eq!(
        DecodeFailure::Blocked.into_message(),
        MOUNT_BLOCKED_NOTICE,
        "the page shows the retry notice"
    );
    mount.open();
    assert_quiet(&mut app, &client);
}

#[test]
fn a_slow_read_within_the_limits_is_left_alone() {
    let mut app = TestApp::new();
    let client = start(&mut app, policy(NEVER, NEVER));
    let mount = Mount::shut();
    client.submit(1, true, vec![fetch(page(&mount, 0, MOUNT))]);
    settle(&mut app, || mount.starts() == 1);
    assert_quiet(&mut app, &client);
    assert!(!mount.abandoned());
    mount.open();
    let reply = next(&mut app, &client);
    assert!(reply.value.is_ok());
}

#[test]
fn a_cancelled_read_that_returns_within_the_grace_is_not_quarantined() {
    let mut app = TestApp::new();
    let client = start(&mut app, policy(NEVER, NEVER));
    let mount = Mount::shut();
    client.submit(1, true, vec![fetch(page(&mount, 0, MOUNT))]);
    settle(&mut app, || mount.starts() == 1);
    let disk = Mount::answering();
    client.submit(2, true, vec![fetch(page(&disk, 1, DISK))]);
    assert_eq!(next(&mut app, &client).epoch, 2);
    mount.open();
    assert_quiet(&mut app, &client);
    assert!(!mount.abandoned());

    // The mount took no quarantine, so it reads again at once.
    client.submit(3, true, vec![fetch(page(&mount, 2, MOUNT))]);
    assert!(next(&mut app, &client).value.is_ok());
}

#[test]
fn a_retry_reopens_the_mount_and_a_late_result_never_replaces_the_new_one() {
    let mut app = TestApp::new();
    let client = start(&mut app, policy(NEVER, Duration::ZERO));
    let stuck = Mount::shut();
    client.submit(1, true, vec![fetch(page(&stuck, 0, MOUNT))]);
    assert!(blocked(&next(&mut app, &client)));

    // Retrying reopens the mount for a book opened anew, which reads
    // through a source and a guard of its own.
    client.retry().request();
    let fresh = Mount::answering();
    client.submit(2, true, vec![fetch(page(&fresh, 0, MOUNT))]);
    let recovered = next(&mut app, &client);
    assert_eq!(recovered.epoch, 2);
    assert!(recovered.value.is_ok());

    // The stuck read of the old book returns, with pixels for the same page.
    // They are dropped, not published.
    stuck.open();
    assert_quiet(&mut app, &client);
}

#[test]
fn retries_leave_at_most_the_capped_number_of_workers_stuck_on_a_mount() {
    let mut app = TestApp::new();
    let client = start(&mut app, policy(NEVER, Duration::ZERO));
    let mounts: Vec<_> = (0..=MAX_BLOCKED_PER_DEVICE)
        .map(|_| Mount::shut())
        .collect();
    for (index, mount) in mounts.iter().enumerate() {
        client.retry().request();
        client.submit(
            1 + index as u64,
            true,
            vec![fetch(page(mount, index, MOUNT))],
        );
        let reply = next(&mut app, &client);
        assert!(blocked(&reply), "attempt {index}");
    }
    let started: usize = mounts.iter().map(|mount| mount.starts()).sum();
    assert_eq!(
        started, MAX_BLOCKED_PER_DEVICE,
        "the mount would not take another worker"
    );
    for mount in &mounts {
        mount.open();
    }
    assert_quiet(&mut app, &client);

    // Once the stuck workers have returned, the mount is healthy again. The
    // service learns of each return in its own time, so demand is refused
    // until then and never starts a worker.
    let fresh = Mount::answering();
    let mut recovered = false;
    for epoch in 10..110 {
        client.submit(epoch, true, vec![fetch(page(&fresh, 0, MOUNT))]);
        let reply = next(&mut app, &client);
        if reply.value.is_ok() {
            recovered = true;
            break;
        }
        assert!(blocked(&reply));
        assert_eq!(fresh.starts(), 0);
    }
    assert!(recovered, "the mount never took work again");
}

use lt_core::pyramid::{Pyramid, TileKey};
use lt_raster::{image::Bgra8Image, source::TileRead};

struct Tile(Arc<Mount>);

impl SpriteSource for Tile {
    fn pyramid(&self) -> &Pyramid {
        static PYRAMID: std::sync::OnceLock<Pyramid> = std::sync::OnceLock::new();
        PYRAMID.get_or_init(|| Pyramid::new(512, 512, TileGrid::DEFAULT))
    }

    fn sprite(&self, key: TileKey) -> Bgra8Image {
        let edge = self.pyramid().grid().sprite_edge();
        let _ = key;
        Bgra8Image::from_raw(edge, edge, vec![0; (edge * edge * 4) as usize])
    }

    fn tile_read(&self, _: TileKey) -> Option<TileRead> {
        Some(TileRead {
            input: 1,
            scratch: 1,
            volume: 7,
            serial: true,
        })
    }

    fn read_guard(&self) -> Option<Arc<dyn ReadGuard>> {
        Some(Arc::clone(&self.0) as _)
    }

    fn decode_sprite(&self, key: TileKey, _: &Arc<AtomicBool>) -> Result<Bgra8Image, String> {
        self.0.read();
        Ok(self.sprite(key))
    }
}

#[test]
fn a_page_pinned_for_the_reader_still_names_the_guard_of_its_tiles() {
    let mut app = TestApp::new();
    let client = start(&mut app, policy(NEVER, NEVER));
    let mount = Mount::answering();
    let mut job = page(&mount, 0, MOUNT);
    let read = Arc::clone(&mount);
    job.work.data = Arc::new(move |_| {
        Ok(DecodeOutput {
            page: LoadedPage {
                name: "tiled".into(),
                pixel_aspect: 1.0,
                sprites: Arc::new(Tile(Arc::clone(&read))),
            },
            bytes: 0,
            display_size: (512.0, 512.0),
            detail: None,
        })
    });
    client.submit(1, true, vec![fetch(job)]);
    let ready = next(&mut app, &client);
    let pixels = ready.value.expect("the page decodes");
    let (loaded, _) = client.page(&pixels);
    let guard = loaded.unwrap().sprites.read_guard();
    assert!(
        guard.is_some(),
        "tiles read through the reader's pin are watched"
    );
}

#[test]
fn one_stuck_read_quarantines_one_worker_even_when_another_shares_its_source() {
    let mut app = TestApp::new();
    let client = start(&mut app, policy(NEVER, Duration::ZERO));
    // Two pages of one book read the same source, on a bucket with two slots.
    let mount = Mount::shut();
    client.submit(
        1,
        true,
        vec![
            fetch(page(&mount, 0, Device::Local(7))),
            fetch(page(&mount, 1, Device::Local(7))),
        ],
    );
    settle(&mut app, || mount.starts() == 2 && mount.abandoned());
    // Only the first stuck read is the mount's verdict; the other's reads fail
    // at once on the abandoned source, so it returns and is not stuck.
    let first = next(&mut app, &client);
    assert!(blocked(&first));
    mount.open();
    let second = next(&mut app, &client);
    assert!(second.value.is_ok(), "the other worker was not quarantined");
}

#[test]
fn a_tile_stuck_in_a_mount_is_quarantined_like_a_page() {
    let mut app = TestApp::new();
    let client = start(&mut app, policy(NEVER, Duration::ZERO));
    let mount = Mount::shut();
    let tiles = client.tile_service().tiles(page(&mount, 0, MOUNT).key);
    let key = TileKey {
        level: 0,
        col: 0,
        row: 0,
    };
    let reply = tiles.request(Arc::new(Tile(Arc::clone(&mount))), key);
    settle(&mut app, || mount.abandoned());
    assert!(reply.try_recv().is_err(), "a stuck tile never arrives");
    mount.open();
    assert_quiet(&mut app, &client);
}
