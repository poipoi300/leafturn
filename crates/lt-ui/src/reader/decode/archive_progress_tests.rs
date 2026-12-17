//! Packed-read samples from an archive seek reach the window that waits on
//! the page, and the seek's end clears only the notice it started.

use std::{
    sync::{Condvar, Mutex},
    thread,
    time::Instant,
};

use gpui_kit::TestApp;
use lt_core::locator::{DecodeMember, FileStamp, RootLocator};
use lt_core::pyramid::TileGrid;

use super::*;
use crate::reader::tests::{AnsweringMount, picture};

/// Holds a seek between its first sample and its end until the test opens it.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn wait(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.changed.wait(open).unwrap();
        }
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

const SAMPLE: MemberProgress = MemberProgress {
    packed: 4096,
    total: 65_536,
};

fn key(index: usize) -> DecodeKey {
    DecodeKey {
        source: RootLocator {
            path: "solid book".into(),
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
    }
}

/// A page whose decode reports `samples`, waiting at `gate` after the first.
fn page(
    index: usize,
    group: Group,
    samples: Vec<Option<MemberProgress>>,
    gate: &Arc<Gate>,
) -> Fetch {
    let gate = Arc::clone(gate);
    Fetch {
        job: DecodeJob {
            key: key(index),
            work: Work {
                data: Arc::new(move |_, progress: ArchiveProgress| {
                    for (at, sample) in samples.iter().enumerate() {
                        if at == 1 {
                            gate.wait();
                        }
                        progress.report(*sample);
                    }
                    Ok(DecodeOutput {
                        page: picture(index, 24, 32),
                        bytes: 0,
                        display_size: (24.0, 32.0),
                        detail: None,
                    })
                }),
                device: Device::Serial(1),
                service: 0,
                cpu: 1,
                bytes: Bytes {
                    input: 1,
                    scratch: 1,
                    output: TileGrid::DEFAULT.sprite_bytes(),
                },
            },
            guard: Some(Arc::new(AnsweringMount)),
        },
        demand: Demand {
            group,
            deadline: Duration::ZERO,
            earliest: Duration::ZERO,
            after: Vec::new(),
            distance: 0,
        },
    }
}

fn start(app: &mut TestApp) -> Client {
    let limits = Limits {
        workers: 2,
        prefetch: 0,
        ..Limits::default()
    };
    let policy = MountPolicy {
        cancel_grace: Duration::from_secs(3600),
        stall_limit: Duration::from_secs(3600),
        poll: Duration::from_millis(1),
    };
    app.update(|cx| DecodeService::start(cx, limits, policy))
        .client()
}

fn settle<T>(app: &mut TestApp, mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "the service did not settle");
        app.advance_clock(Duration::from_millis(1));
        app.run_until_parked();
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_visible_seek_reports_its_samples_then_ends_before_its_page() {
    let mut app = TestApp::new();
    let client = start(&mut app);
    let gate = Arc::new(Gate::default());
    client.submit(
        1,
        true,
        vec![page(
            0,
            Group::VisiblePreview,
            vec![Some(SAMPLE), None],
            &gate,
        )],
    );

    let started = settle(&mut app, || client.archive_updates.try_recv().ok());
    assert_eq!(started.epoch, 1);
    assert_eq!(*started.key, key(0));
    assert_eq!(started.sample, Some(SAMPLE));
    assert!(
        client.ready.try_recv().is_err(),
        "the page is still seeking"
    );

    gate.open();
    let ended = settle(&mut app, || client.archive_updates.try_recv().ok());
    assert_eq!((ended.epoch, ended.sample), (1, None));
    let ready = settle(&mut app, || client.ready.try_recv().ok());
    assert_eq!(ready.epoch, 1);
    assert!(ready.value.is_ok());
}

#[test]
fn an_end_without_a_reported_seek_and_unseen_pages_send_no_notice() {
    let mut app = TestApp::new();
    let client = start(&mut app);
    let gate = Arc::new(Gate::default());
    gate.open();
    // A visible page whose read ended before any sample started a notice.
    client.submit(
        1,
        true,
        vec![page(0, Group::VisiblePreview, vec![None], &gate)],
    );
    let ready = settle(&mut app, || client.ready.try_recv().ok());
    assert_eq!(ready.epoch, 1);
    // A page read ahead of the reader shows no progress, however it seeks.
    client.submit(
        2,
        true,
        vec![page(1, Group::Imminent, vec![Some(SAMPLE), None], &gate)],
    );
    let ready = settle(&mut app, || client.ready.try_recv().ok());
    assert_eq!(ready.epoch, 2);
    assert!(
        client.archive_updates.try_recv().is_err(),
        "no seek notice reached the window"
    );
}
