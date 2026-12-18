use super::*;

type Table = Scheduler<u32, u32, u32>;

#[derive(Default)]
struct Clock(Duration);

impl Clock {
    fn tick(&mut self, ms: u64) -> Duration {
        self.0 += Duration::from_millis(ms);
        self.0
    }
}

fn subscriber(owner: u64, epoch: u64) -> Subscriber {
    Subscriber { owner, epoch }
}

fn request(
    table: &mut Table,
    reader: Subscriber,
    key: u32,
    group: Group,
    after: Vec<u32>,
) -> Subscription<u32> {
    table.subscribe(
        reader,
        key,
        Demand {
            group,
            deadline: Duration::from_millis(u64::from(key)),
            earliest: Duration::ZERO,
            after,
            distance: 1,
        },
        Work {
            data: key,
            device: Device::Local(u64::from(key / 10)),
            service: key % 2,
            cpu: 1,
            bytes: Bytes {
                input: 2 * MIB,
                scratch: 4 * MIB,
                output: 6 * MIB,
            },
        },
    )
}

fn finish(table: &mut Table, clock: &mut Clock, work: Dispatch<u32, u32>) -> Publication<u32> {
    table
        .complete(work.attempt, clock.tick(10), Some((work.data, 5 * MIB)))
        .unwrap()
}

#[test]
fn shared_decode_uses_one_lease_and_reserves_foreground_capacity() {
    let mut clock = Clock::default();
    for limits in [Limits::default(), Limits::low_memory()] {
        let mut table = Table::new(limits);
        assert_eq!(table.limits().workers, 4);
        let a = subscriber(10, 0);
        let b = subscriber(20, 0);
        table.advance(a);
        table.advance(b);
        for reader in [a, b] {
            assert!(matches!(
                request(&mut table, reader, 10, Group::VisiblePreview, vec![]),
                Subscription::Waiting
            ));
        }
        for (key, group, after) in [
            (11, Group::VisibleRefinement, vec![10]),
            (20, Group::Imminent, vec![21, 22]),
            (21, Group::Imminent, vec![]),
            (22, Group::Imminent, vec![]),
            (30, Group::Background, vec![]),
            (40, Group::Background, vec![]),
        ] {
            request(&mut table, a, key, group, after);
        }
        let current = table.dispatch(clock.0).unwrap();
        assert_eq!(current.key, 10);
        assert_eq!(current.subscribers, [a, b]);
        assert_eq!(table.charged_bytes(), 12 * MIB);
        let shared = finish(&mut table, &mut clock, current);
        let Some(pinned) = shared.value else {
            panic!("visible page missing")
        };
        let Subscription::Resident(alias) =
            request(&mut table, a, 10, Group::VisiblePreview, vec![])
        else {
            panic!("shared result missing");
        };
        assert!(pinned.ptr_eq(&alias));
        assert_eq!(table.charged_bytes(), 5 * MIB);
        let detail = table.dispatch(clock.0).unwrap();
        assert_eq!(detail.key, 11);
        finish(&mut table, &mut clock, detail);

        let left = table.dispatch(clock.0).unwrap();
        assert_eq!(left.key, 21);
        let background = table.dispatch(clock.0).unwrap();
        assert_eq!(background.key, 30);
        let spare = table.dispatch(clock.0).unwrap();
        assert_eq!(spare.key, 40);
        assert!(table.dispatch(clock.0).is_none());
        request(&mut table, b, 20, Group::VisiblePreview, vec![]);
        table.cancel(b, &20);
        request(&mut table, b, 50, Group::VisiblePreview, vec![]);
        let foreground = table.dispatch(clock.0).unwrap();
        assert_eq!(foreground.key, 50);
        assert!(table.charged_bytes() <= limits.bytes);
        finish(&mut table, &mut clock, foreground);
        finish(&mut table, &mut clock, left);
        finish(&mut table, &mut clock, background);
        let right = table.dispatch(clock.0).unwrap();
        assert_eq!(right.key, 22);
        finish(&mut table, &mut clock, spare);
        finish(&mut table, &mut clock, right);
        let next_detail = table.dispatch(clock.0).unwrap();
        assert_eq!(next_detail.key, 20);
        finish(&mut table, &mut clock, next_detail);
    }

    let mut table = Table::new(Limits {
        bytes: 26 * MIB,
        decoded: 19 * MIB,
        prefetch: 16 * MIB,
        ..Limits::default()
    });
    let a = subscriber(0, 0);
    table.advance(a);
    for (key, group) in [
        (1, Group::VisiblePreview),
        (2, Group::VisibleRefinement),
        (3, Group::Imminent),
    ] {
        request(&mut table, a, key, group, vec![]);
        let work = table.dispatch(clock.0).unwrap();
        finish(&mut table, &mut clock, work);
    }
    let Subscription::Resident(pinned) = request(&mut table, a, 1, Group::VisiblePreview, vec![])
    else {
        panic!("fallback missing");
    };
    request(&mut table, a, 4, Group::VisiblePreview, vec![]);
    let work = table.dispatch(clock.0).unwrap();
    let replacement = finish(&mut table, &mut clock, work).value.unwrap();
    assert_eq!((*pinned, *replacement), (1, 4));
    assert!(!table.cache_index.contains_key(&3));
    assert!(table.cache_index.contains_key(&2));
    assert!(table.cache_index.contains_key(&1));
}

#[test]
fn cancelled_or_stale_attempts_never_publish_to_the_current_view() {
    let mut clock = Clock::default();
    let mut horizon = Horizon::default();
    assert_eq!(horizon.reach(), (1, 2));
    let mut table = Table::new(Limits::low_memory());
    let a = subscriber(1, 0);
    let b = subscriber(2, 0);
    table.advance(a);
    table.advance(b);
    request(&mut table, a, 0, Group::VisiblePreview, vec![]);
    let first = table.dispatch(clock.0).unwrap();
    let fallback = finish(&mut table, &mut clock, first).value.unwrap();

    for reader in [a, b] {
        request(&mut table, reader, 10, Group::VisiblePreview, vec![]);
    }
    let old = table.dispatch(clock.0).unwrap();
    table.cancel(a, &10);
    assert!(!old.cancelled.load(Ordering::Acquire));
    table.close(b.owner);
    assert!(old.cancelled.load(Ordering::Acquire));

    let a1 = subscriber(a.owner, 1);
    table.advance(a1);
    horizon.turn(clock.tick(20), false, false);
    request(&mut table, a1, 30, Group::VisiblePreview, vec![]);
    let opposite = table.dispatch(clock.0).unwrap();

    let a2 = subscriber(a.owner, 2);
    table.advance(a2);
    horizon.turn(clock.tick(20), false, false);
    assert_eq!(horizon.detail_after(), clock.0 + Duration::from_millis(100));
    assert!(opposite.cancelled.load(Ordering::Acquire));
    assert!(matches!(
        request(&mut table, a1, 99, Group::VisiblePreview, vec![]),
        Subscription::Stale
    ));
    request(&mut table, a2, 10, Group::VisiblePreview, vec![]);
    assert!(table.dispatch(clock.0).is_none());
    assert_eq!(table.charged_bytes(), 29 * MIB);
    assert!(
        table
            .complete(old.attempt, clock.tick(5), Some((10, 5 * MIB)))
            .is_none()
    );

    let fresh = table.dispatch(clock.0).unwrap();
    assert_ne!(fresh.attempt, old.attempt);
    assert!(table.complete(old.attempt, clock.0, None).is_none());
    assert!(
        table
            .complete(opposite.attempt, clock.tick(5), Some((30, 5 * MIB)))
            .is_none()
    );
    assert_eq!(table.charged_bytes(), 17 * MIB);
    let result = finish(&mut table, &mut clock, fresh);
    assert_eq!(result.subscribers, [a2]);
    assert_eq!((*fallback, *result.value.unwrap()), (0, 10));
    assert_eq!(table.charged_bytes(), 10 * MIB);
}

#[test]
fn eligibility_checks_time_device_cpu_and_atomic_byte_credit() {
    let mut table = Table::new(Limits {
        workers: 99,
        ..Limits::low_memory()
    });
    let a = subscriber(1, 0);
    table.advance(a);
    let add = |table: &mut Table, key, cpu, group, next| {
        table.subscribe(
            a,
            key,
            Demand {
                group,
                deadline: Duration::ZERO,
                earliest: Duration::from_millis(next),
                after: vec![],
                distance: 0,
            },
            Work {
                data: key,
                device: Device::Serial(9),
                service: 0,
                cpu,
                bytes: Bytes {
                    input: 4 * MIB,
                    scratch: 16 * MIB,
                    output: 4 * MIB,
                },
            },
        )
    };
    assert!(matches!(
        add(&mut table, 1, 4, Group::Background, 0),
        Subscription::TooLarge
    ));
    assert!(matches!(
        add(&mut table, 2, 0, Group::VisiblePreview, 0),
        Subscription::TooLarge
    ));
    add(&mut table, 3, 2, Group::Imminent, 100);
    add(&mut table, 4, 2, Group::VisiblePreview, 0);
    let visible = table.dispatch(Duration::ZERO).unwrap();
    assert_eq!(visible.key, 4);
    assert_eq!(table.charged_bytes(), 24 * MIB);
    assert!(table.dispatch(Duration::from_millis(100)).is_none());
    let result = table
        .complete(
            visible.attempt,
            Duration::from_millis(50),
            Some((4, 5 * MIB)),
        )
        .unwrap();
    assert!(result.value.is_none());
    assert_eq!(table.charged_bytes(), 0);
    let before = Duration::from_millis(99);
    assert!(table.dispatch(before).is_none());
    assert_eq!(table.wake_after(before), Some(Duration::from_millis(100)));
    let later = table.dispatch(Duration::from_millis(100)).unwrap();
    assert_eq!(later.key, 3);
}

#[test]
fn spread_reach_tracks_ready_turns_and_misses() {
    let mut clock = Clock::default();
    let mut horizon = Horizon::default();
    for _ in 0..6 {
        horizon.turn(clock.tick(50), true, true);
    }
    assert_eq!(horizon.reach(), (1, 6));
    horizon.turn(clock.tick(50), true, false);
    horizon.turn(clock.tick(50), true, false);
    assert_eq!(horizon.reach(), (1, 1));
    horizon.turn(clock.tick(300), true, true);
    assert_eq!(horizon.reach(), (1, 2));
}

#[test]
fn previews_survive_detail_admission_and_cold_pages_yield_to_prefetch() {
    let mut table = Table::new(Limits {
        bytes: 100,
        decoded: 100,
        prefetch: 70,
        ..Limits::default()
    });
    let a = subscriber(1, 0);
    table.advance(a);
    let add = |table: &mut Table, key, group, bytes, after| {
        table.subscribe(
            a,
            key,
            Demand {
                group,
                deadline: Duration::ZERO,
                earliest: Duration::ZERO,
                after,
                distance: 0,
            },
            Work {
                data: key,
                device: Device::Local(1),
                service: 0,
                cpu: 1,
                bytes: Bytes {
                    input: 0,
                    scratch: 0,
                    output: bytes,
                },
            },
        )
    };
    for key in 0..=2 {
        add(&mut table, key, Group::VisiblePreview, 20, vec![]);
        let work = table.dispatch(Duration::ZERO).unwrap();
        table.complete(work.attempt, Duration::ZERO, Some((key, 20)));
    }
    for key in 3..=4 {
        add(&mut table, key, Group::Imminent, 20, vec![]);
        let work = table.dispatch(Duration::ZERO).unwrap();
        table.complete(work.attempt, Duration::ZERO, Some((key, 20)));
    }
    add(&mut table, 5, Group::Imminent, 50, vec![3, 4]);
    assert!(table.dispatch(Duration::ZERO).is_none());
    assert!(matches!(
        add(&mut table, 3, Group::VisiblePreview, 20, vec![]),
        Subscription::Resident(_)
    ));
    table.cancel(a, &5);
    add(&mut table, 6, Group::Imminent, 30, vec![]);
    assert_eq!(table.dispatch(Duration::ZERO).unwrap().key, 6);
    assert!(!table.cache_index.contains_key(&0));
}

#[test]
fn retarget_and_join_keep_viable_work_and_reclassify_residency() {
    let mut table = Table::new(Limits {
        bytes: 100,
        decoded: 100,
        prefetch: 30,
        ..Limits::default()
    });
    let a = subscriber(1, 0);
    let b = subscriber(2, 0);
    let add = |table: &mut Table, id, group, cpu, output| {
        table.subscribe(
            id,
            0,
            Demand {
                group,
                deadline: Duration::ZERO,
                earliest: Duration::ZERO,
                after: vec![],
                distance: 0,
            },
            Work {
                data: 0,
                device: Device::Local(1),
                service: 0,
                cpu,
                bytes: Bytes {
                    input: 0,
                    scratch: 0,
                    output,
                },
            },
        )
    };
    table.advance(a);
    table.advance(b);
    add(&mut table, a, Group::VisiblePreview, 4, 40);
    add(&mut table, b, Group::Imminent, 1, 25);
    let running = table.dispatch(Duration::ZERO).unwrap();
    table.close(a.owner);
    assert!(running.cancelled.load(Ordering::Acquire));
    assert_eq!(table.charged_bytes(), 40);
    assert!(
        table
            .complete(running.attempt, Duration::ZERO, Some((0, 40)))
            .is_none()
    );
    assert_eq!(table.charged_bytes(), 0);

    let a1 = subscriber(1, 1);
    table.advance(a1);
    add(&mut table, a1, Group::VisiblePreview, 4, 40);
    add(&mut table, b, Group::Imminent, 1, 25);
    table.close(a1.owner);
    let b1 = subscriber(b.owner, 1);
    table.retarget(b1, &[0]);
    let running = table.dispatch(Duration::ZERO).unwrap();
    assert_eq!(running.subscribers, [b1]);
    let b2 = subscriber(b.owner, 2);
    table.retarget(b2, &[0]);
    table.retarget(b1, &[]);
    assert!(!running.cancelled.load(Ordering::Acquire));
    assert_eq!(
        table
            .complete(running.attempt, Duration::ZERO, Some((0, 25)))
            .unwrap()
            .subscribers,
        [b2]
    );
}

#[test]
fn leases_check_each_pool_and_reject_wrapped_totals() {
    let mut table = Table::new(Limits {
        bytes: u64::MAX,
        input: u64::MAX,
        scratch: 5,
        decoded: 5,
        ..Limits::default()
    });
    let a = subscriber(1, 0);
    table.advance(a);
    let add = |table: &mut Table, key, input, scratch, output| {
        table.subscribe(
            a,
            key,
            Demand {
                group: Group::VisiblePreview,
                deadline: Duration::ZERO,
                earliest: Duration::ZERO,
                after: vec![],
                distance: 0,
            },
            Work {
                data: key,
                device: Device::Local(u64::from(key)),
                service: 0,
                cpu: 1,
                bytes: Bytes {
                    input,
                    scratch,
                    output,
                },
            },
        )
    };
    assert!(matches!(
        add(&mut table, 0, u64::MAX, 1, 0),
        Subscription::TooLarge
    ));
    assert!(matches!(
        add(&mut table, 0, 0, 6, 0),
        Subscription::TooLarge
    ));
    add(&mut table, 1, u64::MAX - 5, 5, 0);
    add(&mut table, 2, 6, 0, 0);
    add(&mut table, 3, 0, 1, 0);
    assert_eq!(table.dispatch(Duration::ZERO).unwrap().key, 1);
    assert_eq!(table.charged_bytes(), u64::MAX);
    assert!(table.dispatch(Duration::ZERO).is_none());
}

#[test]
fn a_rejected_retarget_drops_the_old_foreground_priority() {
    let mut table = Table::new(Limits::default());
    let a = subscriber(1, 0);
    table.advance(a);
    let add = |table: &mut Table, id, group| {
        table.subscribe(
            id,
            0,
            Demand {
                group,
                deadline: Duration::ZERO,
                earliest: Duration::ZERO,
                after: vec![],
                distance: 0,
            },
            Work {
                data: 0,
                device: Device::Local(1),
                service: 0,
                cpu: 4,
                bytes: Bytes {
                    input: 1,
                    scratch: 1,
                    output: 1,
                },
            },
        )
    };
    assert!(matches!(
        add(&mut table, a, Group::VisiblePreview),
        Subscription::Waiting
    ));
    let a = subscriber(1, 1);
    table.retarget(a, &[0]);
    assert!(matches!(
        add(&mut table, a, Group::Imminent),
        Subscription::TooLarge
    ));
    assert!(table.dispatch(Duration::ZERO).is_none());
}

#[test]
fn pinned_budget_refuses_a_replacement_without_waiting_forever() {
    let mut table = Table::new(Limits {
        bytes: 24 * MIB,
        decoded: 9 * MIB,
        ..Limits::default()
    });
    let reader = subscriber(1, 0);
    table.advance(reader);
    request(&mut table, reader, 0, Group::VisiblePreview, vec![]);
    let mut clock = Clock::default();
    let job = table.dispatch(clock.0).unwrap();
    let fallback = finish(&mut table, &mut clock, job).value.unwrap();
    request(&mut table, reader, 1, Group::VisiblePreview, vec![]);
    assert!(table.dispatch(clock.0).is_none());
    assert_eq!(
        table.reject_pinned(clock.0, |_| true),
        Some((1, vec![reader]))
    );
    assert_eq!(*fallback, 0);
    assert_eq!(table.charged_bytes(), 5 * MIB);
    request(&mut table, reader, 1, Group::VisibleRefinement, vec![]);
    assert!(table.dispatch(clock.0).is_none());
    assert!(table.reject_pinned(clock.0, |key| *key != 1).is_none());
    drop(fallback);
    assert_eq!(table.dispatch(clock.0).unwrap().key, 1);
}

#[test]
fn measured_p90_slack_precedes_the_earlier_raw_deadline() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    let mut clock = Clock::default();
    table.advance(reader);
    let add = |table: &mut Table, key, service, deadline| {
        table.subscribe(
            reader,
            key,
            Demand {
                group: Group::VisiblePreview,
                deadline,
                earliest: Duration::ZERO,
                after: vec![],
                distance: 0,
            },
            Work {
                data: key,
                device: Device::Local(1),
                service,
                cpu: 1,
                bytes: Bytes {
                    input: 1,
                    scratch: 1,
                    output: 1,
                },
            },
        )
    };
    for key in 0..18 {
        add(&mut table, key, 1, clock.0);
        let work = table.dispatch(clock.0).unwrap();
        let took = if key < 2 {
            1_000
        } else if key < 15 {
            5
        } else {
            70
        };
        table.complete(work.attempt, clock.tick(took), Some((key, 1)));
    }
    assert_eq!(
        table.service[&(Device::Local(1), 1)].p90(),
        Duration::from_millis(70)
    );
    add(&mut table, 100, 1, clock.0 + Duration::from_millis(60));
    add(&mut table, 101, 0, clock.0 + Duration::from_millis(45));
    assert_eq!(table.dispatch(clock.0).unwrap().key, 100);
}

/// Subscribes `reader` to `key` on `device` with the standard credit.
fn on(
    table: &mut Table,
    reader: Subscriber,
    key: u32,
    device: Device,
    group: Group,
) -> Subscription<u32> {
    table.subscribe(
        reader,
        key,
        Demand {
            group,
            deadline: Duration::from_millis(u64::from(key)),
            earliest: Duration::ZERO,
            after: vec![],
            distance: 0,
        },
        Work {
            data: key,
            device,
            service: 0,
            cpu: 1,
            bytes: Bytes {
                input: 2 * MIB,
                scratch: 4 * MIB,
                output: 6 * MIB,
            },
        },
    )
}

/// A worker thread reading a mount the test controls: every message is a
/// chunk arriving. An interruptible source checks the cancellation flag at
/// each chunk, as the ZIP decode loop does; an uninterruptible one is stuck
/// in a read that only the mount can end, whatever the flag says.
fn mount_worker(
    cancelled: Arc<AtomicBool>,
    chunks: std::sync::mpsc::Receiver<()>,
    interruptible: bool,
) -> std::thread::JoinHandle<Result<(), &'static str>> {
    std::thread::spawn(move || {
        while chunks.recv().is_ok() {
            if !interruptible {
                return Ok(());
            }
            if cancelled.load(Ordering::Acquire) {
                return Err("cancelled");
            }
        }
        Ok(())
    })
}

#[test]
fn blocked_zip_mount_keeps_foreground_work_available_elsewhere() {
    use std::sync::mpsc;

    let mut clock = Clock::default();
    // Two workers: two stuck mounts would starve everything else if they kept their slots.
    let mut table = Table::new(Limits {
        workers: 2,
        ..Limits::default()
    });
    let (share_a, share_b, share_c) = (Device::Serial(1), Device::Serial(2), Device::Serial(4));
    let disk = Device::Local(3);
    let reader = subscriber(1, 0);
    table.advance(reader);

    // An interruptible source: the reader turns the page and the worker stops
    // at its next chunk. Nothing is quarantined, nothing is published.
    on(&mut table, reader, 1, share_a, Group::VisiblePreview);
    let work = table.dispatch(clock.0).unwrap();
    let (chunks, arrivals) = mpsc::channel();
    let worker = mount_worker(Arc::clone(&work.cancelled), arrivals, true);
    chunks.send(()).unwrap();
    let reader = subscriber(1, 1);
    table.advance(reader);
    assert!(work.cancelled.load(Ordering::Acquire));
    // The worker may already have seen the cancel at the first chunk and
    // gone; a chunk after the cancel is all that is needed to reach it.
    let _ = chunks.send(());
    assert_eq!(worker.join().unwrap(), Err("cancelled"));
    assert!(
        table
            .complete(work.attempt, clock.tick(5), Some((1, MIB)))
            .is_none()
    );
    assert_eq!(table.charged_bytes(), 0);
    assert_eq!(table.blocked_workers(), 0);
    assert!(!table.is_quarantined(share_a));

    // Two uninterruptible mounts, each with a page the reader still wants.
    let mut gates = Vec::new();
    let mut stuck = Vec::new();
    for (key, device) in [(2, share_a), (4, share_c)] {
        on(&mut table, reader, key, device, Group::VisiblePreview);
        let work = table.dispatch(clock.0).unwrap();
        let (gate, arrivals) = mpsc::channel();
        gates.push(gate);
        stuck.push((
            work.attempt,
            mount_worker(Arc::clone(&work.cancelled), arrivals, false),
        ));
    }
    // Without a quarantine both workers are held, and a third mount waits behind them.
    on(&mut table, reader, 5, share_b, Group::VisiblePreview);
    assert!(table.dispatch(clock.0).is_none());

    let (attempt_a, attempt_c) = (stuck[0].0, stuck[1].0);
    let blocked = table.quarantine(attempt_a).unwrap();
    assert_eq!((blocked.key, blocked.subscribers), (2, vec![reader]));
    let blocked = table.quarantine(attempt_c).unwrap();
    assert_eq!((blocked.key, blocked.subscribers), (4, vec![reader]));
    assert!(table.quarantine(attempt_a).is_none(), "once per execution");
    assert!(table.is_quarantined(share_a) && table.is_quarantined(share_c));
    assert!(!table.is_quarantined(share_b));
    assert_eq!(table.blocked_workers(), 2);
    // A stuck worker's credit stays charged: the kernel may still write into its buffers.
    assert_eq!(table.charged_bytes(), 2 * 12 * MIB);

    // Foreground work elsewhere runs on both workers.
    on(&mut table, reader, 6, disk, Group::VisiblePreview);
    let elsewhere = table.dispatch(clock.0).unwrap();
    assert_eq!(elsewhere.key, 5);
    let local = table.dispatch(clock.0).unwrap();
    assert_eq!(local.key, 6);
    table.complete(elsewhere.attempt, clock.tick(5), None);
    table.complete(local.attempt, clock.tick(5), None);

    // New demand for a stuck mount is refused at once, never queued behind the stuck read.
    on(&mut table, reader, 7, share_a, Group::VisiblePreview);
    assert!(table.dispatch(clock.0).is_none());
    assert_eq!(table.reject_quarantined(), Some((7, vec![reader])));
    assert_eq!(table.reject_quarantined(), None);

    // Retry on mount A: the replacement runs, publishes its own pixels, and
    // the stuck read's late result is dropped instead of replacing them.
    assert!(table.retry_device(share_a));
    on(&mut table, reader, 2, share_a, Group::VisiblePreview);
    let probe = table.dispatch(clock.0).unwrap();
    assert_ne!(probe.attempt, attempt_a);
    let published = table
        .complete(probe.attempt, clock.tick(5), Some((22, 5 * MIB)))
        .unwrap();
    assert_eq!(published.subscribers, [reader]);
    assert_eq!(*published.value.unwrap(), 22);
    gates.remove(0).send(()).unwrap();
    let (_, stale) = stuck.remove(0);
    assert_eq!(stale.join().unwrap(), Ok(()));
    assert!(
        table
            .complete(attempt_a, clock.tick(5), Some((99, 5 * MIB)))
            .is_none()
    );
    let Subscription::Resident(kept) = on(&mut table, reader, 2, share_a, Group::VisiblePreview)
    else {
        panic!("the replacement's pixels are resident")
    };
    assert_eq!(*kept, 22);
    assert!(!table.is_quarantined(share_a));
    assert_eq!(table.blocked_workers(), 1);

    // Retry on mount C where the replacement is stuck too: the mount is closed
    // after two stuck workers, and no third execution ever starts.
    let mut started_on_c = 1;
    assert!(table.retry_device(share_c));
    assert!(!table.is_quarantined(share_c));
    on(&mut table, reader, 4, share_c, Group::VisiblePreview);
    let probe = table.dispatch(clock.0).unwrap();
    started_on_c += 1;
    let (gate, arrivals) = mpsc::channel();
    gates.push(gate);
    stuck.push((
        probe.attempt,
        mount_worker(Arc::clone(&probe.cancelled), arrivals, false),
    ));
    let blocked = table.quarantine(probe.attempt).unwrap();
    assert_eq!(blocked.subscribers, [reader]);
    assert_eq!(table.blocked_workers(), MAX_BLOCKED_PER_DEVICE);
    assert!(!table.retry_device(share_c));
    for key in 11..20 {
        on(&mut table, reader, key, share_c, Group::VisiblePreview);
        assert!(table.dispatch(clock.0).is_none());
        assert_eq!(table.reject_quarantined().unwrap().0, key);
    }
    assert_eq!(started_on_c, MAX_BLOCKED_PER_DEVICE);

    // The mount answers at last: both stuck reads return, publish nothing and
    // free their credit, and the mount works again.
    for (gate, (attempt, worker)) in gates.drain(..).zip(stuck.drain(..)) {
        gate.send(()).unwrap();
        assert_eq!(worker.join().unwrap(), Ok(()));
        assert!(
            table
                .complete(attempt, clock.tick(5), Some((77, 5 * MIB)))
                .is_none()
        );
    }
    assert_eq!(table.blocked_workers(), 0);
    assert!(!table.is_quarantined(share_c));
    assert!(!table.is_resident(&4));
    assert_eq!(
        table.charged_bytes(),
        5 * MIB,
        "only the replacement's pixels"
    );
    on(&mut table, reader, 30, share_c, Group::VisiblePreview);
    assert_eq!(table.dispatch(clock.0).unwrap().key, 30);
}

#[test]
fn quarantine_ignores_cpu_only_and_unknown_executions() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    table.advance(reader);
    on(&mut table, reader, 1, Device::Memory, Group::VisiblePreview);
    let work = table.dispatch(Duration::ZERO).unwrap();
    assert!(table.quarantine(work.attempt).is_none());
    assert!(table.retry_device(Device::Serial(9)), "nothing to retry");
    assert!(table.complete(work.attempt, Duration::ZERO, None).is_some());
    assert!(table.quarantine(work.attempt).is_none());
}

#[test]
fn a_global_cap_stops_retries_across_mounts() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    table.advance(reader);
    for mount in 0..u64::try_from(MAX_BLOCKED_TOTAL).unwrap() {
        on(
            &mut table,
            reader,
            100 + u32::try_from(mount).unwrap(),
            Device::Serial(mount),
            Group::VisiblePreview,
        );
        let work = table.dispatch(Duration::ZERO).unwrap();
        table.quarantine(work.attempt).unwrap();
    }
    assert_eq!(table.blocked_workers(), MAX_BLOCKED_TOTAL);
    assert!(
        !table.retry_device(Device::Serial(0)),
        "four mounts are already stuck"
    );
}

#[test]
fn a_stuck_worker_does_not_block_rejecting_pinned_demand() {
    let mut table = Table::new(Limits {
        bytes: 12 * MIB,
        decoded: 12 * MIB,
        ..Limits::default()
    });
    let reader = subscriber(1, 0);
    table.advance(reader);
    on(
        &mut table,
        reader,
        1,
        Device::Serial(1),
        Group::VisiblePreview,
    );
    let work = table.dispatch(Duration::ZERO).unwrap();
    table.quarantine(work.attempt).unwrap();
    on(
        &mut table,
        reader,
        2,
        Device::Local(2),
        Group::VisiblePreview,
    );
    assert!(
        table.dispatch(Duration::ZERO).is_none(),
        "the stuck credit fills the budget"
    );
    let (key, subscribers) = table.reject_pinned(Duration::ZERO, |_| true).unwrap();
    assert_eq!((key, subscribers), (2, vec![reader]));
}

#[test]
fn overlapping_retries_never_exceed_the_stuck_worker_caps() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    table.advance(reader);
    for mount in 0..3_u32 {
        on(
            &mut table,
            reader,
            mount,
            Device::Serial(u64::from(mount)),
            Group::VisiblePreview,
        );
        let work = table.dispatch(Duration::ZERO).unwrap();
        table.quarantine(work.attempt).unwrap();
    }
    // One granted retry may add a fourth stuck worker, so a second is refused
    // until the first replacement is resolved.
    assert!(table.retry_device(Device::Serial(0)));
    assert!(!table.retry_device(Device::Serial(1)));
    on(
        &mut table,
        reader,
        10,
        Device::Serial(0),
        Group::VisiblePreview,
    );
    let probe = table.dispatch(Duration::ZERO).unwrap();
    table.quarantine(probe.attempt).unwrap();
    assert_eq!(table.blocked_workers(), MAX_BLOCKED_TOTAL);
    assert!(!table.retry_device(Device::Serial(1)));
}

#[test]
fn a_reopened_device_offers_only_the_slots_its_cap_leaves() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    table.advance(reader);
    let disk = Device::Local(77);
    on(&mut table, reader, 20, disk, Group::VisiblePreview);
    let stuck = table.dispatch(Duration::ZERO).unwrap();
    table.quarantine(stuck.attempt).unwrap();
    assert!(table.retry_device(disk));
    for key in 21..23 {
        on(&mut table, reader, key, disk, Group::VisiblePreview);
    }
    // A disk has two read slots, but one stuck worker leaves room for one more.
    assert_eq!(table.dispatch(Duration::ZERO).unwrap().key, 21);
    assert!(
        table.dispatch(Duration::ZERO).is_none(),
        "one slot stays closed"
    );
}

#[test]
fn a_quarantined_route_does_not_drop_a_subscriber_with_a_healthy_one() {
    let mut table = Table::new(Limits::default());
    let (first, second) = (subscriber(1, 0), subscriber(2, 0));
    table.advance(first);
    table.advance(second);
    on(
        &mut table,
        first,
        1,
        Device::Serial(1),
        Group::VisiblePreview,
    );
    let stuck = table.dispatch(Duration::ZERO).unwrap();
    table.quarantine(stuck.attempt).unwrap();
    // Key 2 wants the stuck mount from one reader and a busy disk from another.
    let busy = Device::Local(5);
    let mut running = Vec::new();
    for key in [3, 4] {
        on(&mut table, second, key, busy, Group::VisiblePreview);
        running.push(table.dispatch(Duration::ZERO).unwrap());
    }
    on(
        &mut table,
        first,
        2,
        Device::Serial(1),
        Group::VisiblePreview,
    );
    on(&mut table, second, 2, busy, Group::VisiblePreview);
    assert!(table.dispatch(Duration::ZERO).is_none());
    assert_eq!(table.reject_quarantined(), Some((2, vec![first])));
    assert_eq!(table.reject_quarantined(), None);
    // The second reader's demand survived and runs once the disk has a slot.
    table.complete(running.remove(0).attempt, Duration::ZERO, None);
    assert_eq!(table.dispatch(Duration::ZERO).unwrap().key, 2);
}

#[test]
fn a_read_still_in_flight_on_a_stuck_device_counts_against_the_retry_cap() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    table.advance(reader);
    let disk = Device::Local(10);
    let mut running = Vec::new();
    for (key, device) in [
        (1, disk),
        (2, disk),
        (3, Device::Serial(1)),
        (4, Device::Serial(2)),
    ] {
        on(&mut table, reader, key, device, Group::VisiblePreview);
        running.push(table.dispatch(Duration::ZERO).unwrap());
    }
    // One disk read and both shares are stuck; the other disk read could be too.
    for work in [&running[0], &running[2], &running[3]] {
        table.quarantine(work.attempt).unwrap();
    }
    assert_eq!(table.blocked_workers(), 3);
    assert!(
        !table.retry_device(Device::Serial(1)),
        "a retry could make five stuck workers"
    );
    table.complete(running[1].attempt, Duration::ZERO, None);
    assert!(table.retry_device(Device::Serial(1)));
}

#[test]
fn quarantining_a_shared_running_job_fails_only_the_subscribers_of_its_mount() {
    let mut table = Table::new(Limits::default());
    let (first, second) = (subscriber(1, 0), subscriber(2, 0));
    table.advance(first);
    table.advance(second);
    on(
        &mut table,
        first,
        5,
        Device::Serial(1),
        Group::VisiblePreview,
    );
    let stuck = table.dispatch(Duration::ZERO).unwrap();
    // A second window joins the running job through a healthy disk.
    on(
        &mut table,
        second,
        5,
        Device::Local(7),
        Group::VisiblePreview,
    );
    let blocked = table.quarantine(stuck.attempt).unwrap();
    assert_eq!(blocked.subscribers, [first]);
    let rerun = table.dispatch(Duration::ZERO).unwrap();
    assert_eq!((rerun.key, rerun.subscribers), (5, vec![second]));
    assert_ne!(rerun.attempt, stuck.attempt);
    let published = table
        .complete(rerun.attempt, Duration::ZERO, Some((55, MIB)))
        .unwrap();
    assert_eq!(published.subscribers, [second]);
    assert!(
        table
            .complete(stuck.attempt, Duration::ZERO, Some((99, MIB)))
            .is_none()
    );
}

#[test]
fn a_mount_failure_is_not_rejected_as_a_budget_failure() {
    let mut table = Table::new(Limits {
        bytes: 12 * MIB,
        decoded: 12 * MIB,
        ..Limits::default()
    });
    let reader = subscriber(1, 0);
    table.advance(reader);
    on(
        &mut table,
        reader,
        1,
        Device::Serial(1),
        Group::VisiblePreview,
    );
    let work = table.dispatch(Duration::ZERO).unwrap();
    table.quarantine(work.attempt).unwrap();
    on(
        &mut table,
        reader,
        2,
        Device::Serial(1),
        Group::VisiblePreview,
    );
    assert!(table.dispatch(Duration::ZERO).is_none());
    assert_eq!(
        table.reject_pinned(Duration::ZERO, |_| true),
        None,
        "the stuck mount owns this failure"
    );
    assert_eq!(table.reject_quarantined(), Some((2, vec![reader])));
}

#[test]
fn a_retry_is_refused_while_a_fourth_mount_could_still_get_stuck() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    table.advance(reader);
    let mut running = Vec::new();
    for mount in 0..4_u32 {
        on(
            &mut table,
            reader,
            mount,
            Device::Serial(u64::from(mount)),
            Group::VisiblePreview,
        );
        running.push(table.dispatch(Duration::ZERO).unwrap());
    }
    for work in &running[..3] {
        table.quarantine(work.attempt).unwrap();
    }
    // Three are stuck and the fourth read is in flight: a retry could make five.
    assert!(!table.retry_device(Device::Serial(0)));
    table.complete(running[3].attempt, Duration::ZERO, None);
    assert!(table.retry_device(Device::Serial(0)));
    on(
        &mut table,
        reader,
        10,
        Device::Serial(0),
        Group::VisiblePreview,
    );
    let probe = table.dispatch(Duration::ZERO).unwrap();
    table.quarantine(probe.attempt).unwrap();
    assert_eq!(table.blocked_workers(), MAX_BLOCKED_TOTAL);
}

#[test]
fn a_pinned_budget_rejects_only_the_subscribers_on_healthy_mounts() {
    let mut table = Table::new(Limits {
        bytes: 12 * MIB,
        decoded: 12 * MIB,
        ..Limits::default()
    });
    let (first, second) = (subscriber(1, 0), subscriber(2, 0));
    table.advance(first);
    table.advance(second);
    on(
        &mut table,
        first,
        1,
        Device::Serial(1),
        Group::VisiblePreview,
    );
    let stuck = table.dispatch(Duration::ZERO).unwrap();
    table.quarantine(stuck.attempt).unwrap();
    // Key 2 is wanted from the stuck mount now and from a healthy disk later.
    on(
        &mut table,
        first,
        2,
        Device::Serial(1),
        Group::VisiblePreview,
    );
    table.subscribe(
        second,
        2,
        Demand {
            group: Group::VisiblePreview,
            deadline: Duration::ZERO,
            earliest: Duration::from_secs(1),
            after: vec![],
            distance: 0,
        },
        Work {
            data: 2,
            device: Device::Local(3),
            service: 0,
            cpu: 1,
            bytes: Bytes {
                input: 2 * MIB,
                scratch: 4 * MIB,
                output: 6 * MIB,
            },
        },
    );
    // At time zero only the stuck subscriber is eligible, and it is not the budget's to reject.
    assert_eq!(table.reject_pinned(Duration::ZERO, |_| true), None);
    // Once the healthy one is eligible and the budget pins it, only it is rejected.
    assert_eq!(
        table.reject_pinned(Duration::from_secs(1), |_| true),
        Some((2, vec![second]))
    );
    assert_eq!(table.reject_quarantined(), Some((2, vec![first])));
}

#[test]
fn a_granted_retry_does_not_run_once_other_stuck_workers_fill_the_total() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    table.advance(reader);
    let stuck = |table: &mut Table, key: u32, mount: u64| {
        on(
            table,
            reader,
            key,
            Device::Serial(mount),
            Group::VisiblePreview,
        );
        let work = table.dispatch(Duration::ZERO).unwrap();
        table.quarantine(work.attempt).unwrap();
    };
    for mount in 0..3 {
        stuck(&mut table, u32::try_from(mount).unwrap(), mount);
    }
    assert!(table.retry_device(Device::Serial(0)));
    // Fresh demand on a fourth mount is never refused, and it gets stuck.
    stuck(&mut table, 3, 3);
    assert_eq!(table.blocked_workers(), MAX_BLOCKED_TOTAL);
    // The reopened mount now has no room: its demand is refused, not run.
    on(
        &mut table,
        reader,
        10,
        Device::Serial(0),
        Group::VisiblePreview,
    );
    assert!(table.dispatch(Duration::ZERO).is_none());
    assert!(table.is_quarantined(Device::Serial(0)));
    assert_eq!(table.reject_quarantined(), Some((10, vec![reader])));
    assert_eq!(table.blocked_workers(), MAX_BLOCKED_TOTAL);
}

#[test]
fn a_reopened_mount_waits_while_reads_in_flight_could_fill_the_total() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    table.advance(reader);
    on(
        &mut table,
        reader,
        0,
        Device::Serial(0),
        Group::VisiblePreview,
    );
    let first = table.dispatch(Duration::ZERO).unwrap();
    table.quarantine(first.attempt).unwrap();
    assert!(table.retry_device(Device::Serial(0)));
    // Three healthy reads in flight: a fourth stuck one plus the probe would make five.
    let mut running = Vec::new();
    for mount in 1..4_u32 {
        on(
            &mut table,
            reader,
            mount,
            Device::Serial(u64::from(mount)),
            Group::VisiblePreview,
        );
        running.push(table.dispatch(Duration::ZERO).unwrap());
    }
    on(
        &mut table,
        reader,
        10,
        Device::Serial(0),
        Group::VisiblePreview,
    );
    assert!(table.dispatch(Duration::ZERO).is_none(), "the probe waits");
    table.complete(running.remove(0).attempt, Duration::ZERO, None);
    assert_eq!(table.dispatch(Duration::ZERO).unwrap().key, 10);
}

#[test]
fn a_volume_is_quarantined_whatever_its_read_slot_class() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 0);
    table.advance(reader);
    // A ZIP on the share is stuck; a loose image on the same share is another bucket.
    on(
        &mut table,
        reader,
        1,
        Device::Serial(36),
        Group::VisiblePreview,
    );
    let zip = table.dispatch(Duration::ZERO).unwrap();
    table.quarantine(zip.attempt).unwrap();
    assert!(table.is_quarantined(Device::Local(36)));
    on(
        &mut table,
        reader,
        2,
        Device::Local(36),
        Group::VisiblePreview,
    );
    assert!(
        table.dispatch(Duration::ZERO).is_none(),
        "the mount is stuck for both"
    );
    assert_eq!(table.reject_quarantined(), Some((2, vec![reader])));

    // After a retry the volume offers what its one cap leaves, across both classes.
    assert!(table.retry_device(Device::Local(36)));
    for key in 3..6 {
        on(
            &mut table,
            reader,
            key,
            Device::Local(36),
            Group::VisiblePreview,
        );
    }
    let probe = table.dispatch(Duration::ZERO).unwrap();
    assert!(
        table.dispatch(Duration::ZERO).is_none(),
        "one stuck worker leaves one slot"
    );
    table.quarantine(probe.attempt).unwrap();
    assert_eq!(table.blocked_workers(), MAX_BLOCKED_PER_DEVICE);
    assert!(table.dispatch(Duration::ZERO).is_none());
    assert!(!table.retry_device(Device::Serial(36)));
}

#[test]
fn quarantining_a_shared_job_fails_every_subscriber_on_the_stuck_volume() {
    let mut table = Table::new(Limits::default());
    let owners = [subscriber(1, 0), subscriber(2, 0), subscriber(3, 0)];
    for owner in owners {
        table.advance(owner);
    }
    // One key wanted through a stuck share, a loose-file bucket on the same
    // share, and a healthy disk.
    on(
        &mut table,
        owners[0],
        5,
        Device::Serial(71),
        Group::VisiblePreview,
    );
    let stuck = table.dispatch(Duration::ZERO).unwrap();
    on(
        &mut table,
        owners[1],
        5,
        Device::Local(71),
        Group::VisiblePreview,
    );
    on(
        &mut table,
        owners[2],
        5,
        Device::Local(72),
        Group::VisiblePreview,
    );
    let blocked = table.quarantine(stuck.attempt).unwrap();
    assert_eq!(blocked.subscribers, [owners[0], owners[1]]);
    assert_eq!(
        table.dispatch(Duration::ZERO).unwrap().subscribers,
        [owners[2]]
    );
}

/// One page of the 200-page 1988×3056 JPEG book the reader benchmark turns
/// through: a 1024-square preview, and a full-resolution pyramid of about
/// 30.9 MiB that peaks near 32 MiB while it is built. Each is the lease the
/// app asks for and the bytes its result keeps.
const PREVIEW: (Bytes, u64) = (
    Bytes {
        input: 4 * MIB,
        scratch: 24 * MIB,
        output: 8 * MIB,
    },
    7 * MIB / 2,
);
const DETAIL: (Bytes, u64) = (
    Bytes {
        input: 4 * MIB,
        scratch: 26 * MIB,
        output: 32 * MIB,
    },
    31 * MIB,
);

const fn preview(page: u32) -> u32 {
    page * 2
}

const fn detail(page: u32) -> u32 {
    page * 2 + 1
}

/// What a page decode reserves and keeps.
const fn lease(key: u32) -> (Bytes, u64) {
    if key.is_multiple_of(2) {
        PREVIEW
    } else {
        DETAIL
    }
}

/// Replays the demand a reader window makes of facing pages, one spread at
/// a time: what `lt-ui`'s scheduled loader asks for on each turn and once
/// the next spread's previews are in, with every decode finishing before
/// the next turn.
struct SpreadReader {
    table: Table,
    clock: Clock,
    id: Subscriber,
    spreads: i64,
    running: Vec<Dispatch<u32, u32>>,
    /// The pixels on screen, which the reader leases.
    shown: Vec<Lease<u32>>,
}

impl SpreadReader {
    fn new(limits: Limits, spreads: i64) -> Self {
        let mut table = Table::new(limits);
        let id = subscriber(1, 0);
        table.advance(id);
        Self {
            table,
            clock: Clock::default(),
            id,
            spreads,
            running: Vec::new(),
            shown: Vec::new(),
        }
    }

    fn pages(&self, spread: i64) -> Option<[u32; 2]> {
        let first = u32::try_from(spread * 2).ok()?;
        (spread < self.spreads).then_some([first, first + 1])
    }

    fn ask(&mut self, key: u32, group: Group, distance: u8, after: Vec<u32>) -> Subscription<u32> {
        let (bytes, _) = lease(key);
        self.table.subscribe(
            self.id,
            key,
            Demand {
                group,
                deadline: self.clock.0 + Duration::from_millis(35 + 80 * u64::from(distance)),
                earliest: Duration::ZERO,
                after,
                distance,
            },
            Work {
                data: key,
                device: Device::Local(1),
                service: key % 2,
                cpu: 1,
                bytes,
            },
        )
    }

    /// Turns onto `spread`, reading in `direction`, and lets every decode it
    /// asks for finish. Says whether both detail pages were resident when
    /// the turn arrived.
    fn turn(&mut self, spread: i64, direction: i64) -> bool {
        self.id.epoch += 1;
        let current = self.pages(spread).expect("the spread is in the book");
        let mut asks = Vec::new();
        for page in current {
            asks.push((preview(page), Group::VisiblePreview, 0, vec![]));
            asks.push((
                detail(page),
                Group::VisibleRefinement,
                0,
                vec![preview(page)],
            ));
        }
        for (offset, distance) in [(direction, 1), (2 * direction, 2), (-direction, 1)] {
            for page in self.pages(spread + offset).into_iter().flatten() {
                asks.push((preview(page), Group::Imminent, distance, vec![]));
            }
        }
        let keys: Vec<u32> = asks.iter().map(|(key, ..)| *key).collect();
        self.table.retarget(self.id, &keys);
        let ready = current
            .iter()
            .all(|&page| self.table.is_resident(&detail(page)));
        // The new frame replaces the old one on screen.
        self.shown.clear();
        for (key, group, distance, after) in asks {
            if let Subscription::Resident(lease) = self.ask(key, group, distance, after)
                && current.contains(&(key / 2))
            {
                self.shown.push(lease);
            }
        }
        self.drain(current, self.pages(spread + direction));
        ready
    }

    fn drain(&mut self, current: [u32; 2], next: Option<[u32; 2]>) {
        let mut asked = false;
        loop {
            if let Some(next) = next
                && !asked
                && next
                    .iter()
                    .all(|&page| self.table.is_resident(&preview(page)))
            {
                asked = true;
                for page in next {
                    self.ask(
                        detail(page),
                        Group::Imminent,
                        1,
                        next.iter().map(|&page| preview(page)).collect(),
                    );
                }
            }
            while let Some(work) = self.table.dispatch(self.clock.0) {
                self.running.push(work);
            }
            self.assert_within_limits();
            if self.running.is_empty() {
                break;
            }
            let work = self.running.remove(0);
            let (_, bytes) = lease(work.key);
            let publication = self
                .table
                .complete(work.attempt, self.clock.tick(10), Some((work.key, bytes)))
                .unwrap();
            if current.contains(&(work.key / 2))
                && let Some(lease) = publication.value
            {
                self.shown.push(lease);
            }
        }
    }

    fn assert_within_limits(&self) {
        let limits = self.table.limits();
        assert!(self.table.charged_bytes() <= limits.bytes);
        assert!(self.table.resident + self.table.output <= limits.decoded);
        assert!(self.table.speculation + self.table.speculative_resident <= limits.prefetch);
    }

    fn resident(&self, pages: [u32; 2]) -> bool {
        pages.iter().all(|&page| {
            self.table.is_resident(&preview(page)) && self.table.is_resident(&detail(page))
        })
    }

    fn showing(&self, pages: [u32; 2]) -> bool {
        pages
            .iter()
            .all(|&page| self.shown.iter().any(|lease| **lease == detail(page)))
    }
}

#[test]
fn sequential_spread_turns_keep_the_next_spread_resident_under_the_default_budget() {
    let mut reader = SpreadReader::new(Limits::default(), 30);
    reader.turn(0, 1);
    assert!(reader.resident(reader.pages(1).unwrap()));
    for spread in 1..30 {
        assert!(
            reader.turn(spread, 1),
            "turning onto spread {spread} found its detail evicted"
        );
        assert!(reader.showing(reader.pages(spread).unwrap()));
        if let Some(next) = reader.pages(spread + 1) {
            assert!(
                reader.resident(next),
                "spread {} was not ready behind spread {spread}",
                spread + 1
            );
        }
    }
    // Reading back: the first turn changes direction, so only the spread it
    // left was forecast; every later one finds its spread ready.
    reader.turn(28, -1);
    assert!(reader.resident(reader.pages(27).unwrap()));
    for spread in (0..28).rev() {
        assert!(
            reader.turn(spread, -1),
            "turning back onto spread {spread} found its detail evicted"
        );
        assert!(reader.showing(reader.pages(spread).unwrap()));
        if spread > 0 {
            assert!(reader.resident(reader.pages(spread - 1).unwrap()));
        }
    }
}

#[test]
fn sequential_spread_turns_stay_within_the_low_memory_budget() {
    // Detail is too large to speculate on here, so every turn decodes it,
    // and must always get the room to.
    let mut reader = SpreadReader::new(Limits::low_memory(), 12);
    for spread in 0..12 {
        reader.turn(spread, 1);
        assert!(reader.showing(reader.pages(spread).unwrap()));
    }
    for spread in (0..11).rev() {
        reader.turn(spread, -1);
        assert!(reader.showing(reader.pages(spread).unwrap()));
    }
}

#[test]
fn a_low_memory_spread_can_lease_every_visible_tile() {
    // The benchmark's 1988×3056 JPEG pages each hold a pyramid and a 1 MiB
    // seed tile. The fallback holds both 666×1024 previews and their seeds.
    const PREVIEW_BYTES: u64 = 4_629_504;
    const DETAIL_BYTES: u64 = 33_324_520;
    let limits = Limits::low_memory();
    assert_eq!(limits.bytes, 156 * MIB);
    let mut table = Table::new(limits);
    let reader = subscriber(1, 0);
    table.advance(reader);
    let mut visible = Vec::new();
    let pages = [(Group::VisiblePreview, PREVIEW_BYTES); 2]
        .into_iter()
        .chain([(Group::VisibleRefinement, DETAIL_BYTES); 2]);
    let tiles = [(Group::VisibleRefinement, MIB); 12];
    for (key, (group, bytes)) in (0..).zip(pages.chain(tiles)) {
        ask_for(&mut table, reader, (key, group, 0, bytes), vec![]);
        let work = table.dispatch(Duration::ZERO).expect("visible tile fits");
        assert!(table.resident + table.output <= limits.decoded);
        assert!(table.charged_bytes() <= limits.bytes);
        let ready = table
            .complete(work.attempt, Duration::ZERO, Some((key, bytes)))
            .unwrap();
        visible.push(ready.value.unwrap());
    }
}

/// Asks for `key`, whose decode keeps `bytes`, at a reading `distance`.
fn ask_for(
    table: &mut Table,
    id: Subscriber,
    (key, group, distance, bytes): (u32, Group, u8, u64),
    after: Vec<u32>,
) -> Subscription<u32> {
    table.subscribe(
        id,
        key,
        Demand {
            group,
            deadline: Duration::ZERO,
            earliest: Duration::ZERO,
            after,
            distance,
        },
        Work {
            data: key,
            device: Device::Local(1),
            service: 0,
            cpu: 1,
            bytes: Bytes {
                input: 0,
                scratch: 0,
                output: bytes,
            },
        },
    )
}

/// Asks for one result and makes it resident.
fn make_resident(table: &mut Table, id: Subscriber, row: (u32, Group, u8, u64), after: Vec<u32>) {
    ask_for(table, id, row, after);
    let work = table.dispatch(Duration::ZERO).unwrap();
    table.complete(work.attempt, Duration::ZERO, Some((row.0, row.3)));
}

/// Fills a table with resident results: `(key, group, distance, bytes)`.
fn fill(table: &mut Table, id: Subscriber, rows: &[(u32, Group, u8, u64)]) {
    for &row in rows {
        make_resident(table, id, row, vec![]);
    }
}

/// Whether speculative work at `distance`, keeping `bytes`, finds room to
/// start.
fn speculation_starts(table: &mut Table, id: Subscriber, distance: u8, bytes: u64) -> bool {
    ask_for(table, id, (99, Group::Imminent, distance, bytes), vec![]);
    table.dispatch(Duration::ZERO).is_some()
}

#[test]
fn pages_a_reader_left_go_before_its_forecast_and_pay_the_margin() {
    let mut table = Table::new(Limits {
        bytes: 100,
        decoded: 100,
        prefetch: 100,
        ..Limits::default()
    });
    let old = subscriber(1, 0);
    table.advance(old);
    // A page the reader saw and refined, then the forecast of the next turn.
    fill(&mut table, old, &[(1, Group::VisibleRefinement, 0, 10)]);
    let now = subscriber(1, 1);
    table.retarget(now, &[]);
    fill(
        &mut table,
        now,
        &[(2, Group::Imminent, 1, 30), (3, Group::Imminent, 2, 25)],
    );
    // A visible page short of 10 takes the page left behind. The margin
    // past the shortage comes from nothing the reader still expects.
    fill(&mut table, now, &[(4, Group::VisiblePreview, 0, 45)]);
    assert!(!table.is_resident(&1));
    assert!(table.is_resident(&2) && table.is_resident(&3));
    // With nothing left behind, a turn still takes the forecast it needs,
    // farthest first, but never more than it is short of.
    let _shown = request(&mut table, now, 4, Group::VisiblePreview, vec![]);
    fill(&mut table, now, &[(5, Group::VisiblePreview, 0, 20)]);
    assert!(!table.is_resident(&3));
    assert!(table.is_resident(&2));
}

#[test]
fn speculation_never_displaces_a_forecast_as_near_as_its_own() {
    let mut table = Table::new(Limits {
        bytes: 100,
        decoded: 60,
        prefetch: 100,
        ..Limits::default()
    });
    let id = subscriber(1, 0);
    table.advance(id);
    fill(
        &mut table,
        id,
        &[(1, Group::Imminent, 1, 30), (2, Group::Imminent, 2, 30)],
    );
    // The spread after the next waits rather than evict the next one.
    let far = Demand {
        group: Group::Imminent,
        deadline: Duration::ZERO,
        earliest: Duration::ZERO,
        after: vec![],
        distance: 2,
    };
    let work = |key| Work {
        data: key,
        device: Device::Local(1),
        service: 0,
        cpu: 1,
        bytes: Bytes {
            input: 0,
            scratch: 0,
            output: 30,
        },
    };
    table.subscribe(id, 3, far.clone(), work(3));
    assert!(table.dispatch(Duration::ZERO).is_none());
    assert!(table.is_resident(&1) && table.is_resident(&2));
    // The next spread's own detail may displace the farther spread.
    table.cancel(id, &3);
    table.subscribe(
        id,
        4,
        Demand {
            distance: 1,
            after: vec![1],
            ..far
        },
        work(4),
    );
    let next = table.dispatch(Duration::ZERO).unwrap();
    assert!(table.is_resident(&1) && !table.is_resident(&2));
    table.complete(next.attempt, Duration::ZERO, Some((4, 30)));
    assert!(table.is_resident(&4));
}

fn tight() -> Table {
    Table::new(Limits {
        bytes: 100,
        decoded: 60,
        prefetch: 100,
        ..Limits::default()
    })
}

/// A table that two reader windows, `A` and `B`, ask of.
const A: Subscriber = Subscriber { owner: 1, epoch: 0 };
const B: Subscriber = Subscriber { owner: 2, epoch: 0 };

fn shared() -> Table {
    let mut table = tight();
    table.advance(A);
    table.advance(B);
    table
}

#[test]
fn a_window_showing_a_page_leaves_anothers_forecast_of_it_standing() {
    let mut table = shared();
    fill(&mut table, A, &[(1, Group::Imminent, 1, 30)]);
    drop(ask_for(
        &mut table,
        B,
        (1, Group::VisiblePreview, 0, 30),
        vec![],
    ));
    assert!(!speculation_starts(&mut table, A, 1, 40));
    assert!(table.is_resident(&1));
}

#[test]
fn a_window_expecting_a_page_later_leaves_the_nearer_forecast_standing() {
    let mut table = shared();
    fill(&mut table, A, &[(1, Group::Imminent, 1, 30)]);
    drop(ask_for(&mut table, B, (1, Group::Imminent, 4, 30), vec![]));
    assert!(!speculation_starts(&mut table, B, 2, 40));
    assert!(table.is_resident(&1));
}

#[test]
fn a_superseded_forecast_leaves_only_the_farther_one() {
    let mut table = shared();
    fill(&mut table, B, &[(1, Group::Imminent, 5, 30)]);
    drop(ask_for(&mut table, A, (1, Group::Imminent, 1, 30), vec![]));
    table.advance(subscriber(1, 1));
    assert!(speculation_starts(&mut table, B, 2, 40));
    assert!(!table.is_resident(&1));
}

#[test]
fn a_stale_forecast_goes_first_once_released() {
    let mut table = tight();
    let id = subscriber(1, 0);
    table.advance(id);
    fill(
        &mut table,
        id,
        &[(1, Group::Imminent, 1, 30), (2, Group::Imminent, 1, 30)],
    );
    let Subscription::Resident(lease) =
        ask_for(&mut table, id, (1, Group::Imminent, 1, 30), vec![])
    else {
        panic!("the forecast is resident");
    };
    table.invalidate(|key| *key == 1);
    drop(lease);
    // Nobody can ask for the changed page again, so speculation as near as
    // its old forecast takes it before the forecast that still stands.
    assert!(speculation_starts(&mut table, id, 1, 30));
    assert!(!table.is_resident(&1));
    assert!(table.is_resident(&2));
}

#[test]
fn a_forecast_detail_yields_before_its_preview() {
    let mut table = tight();
    let id = subscriber(1, 0);
    table.advance(id);
    // The next spread's preview, then the detail that waited for it.
    fill(&mut table, id, &[(1, Group::Imminent, 1, 10)]);
    make_resident(&mut table, id, (2, Group::Imminent, 1, 40), vec![1]);
    // A turn short of 10 takes the detail: without its preview, the next
    // turn would show nothing until the preview decoded again.
    make_resident(&mut table, id, (3, Group::VisiblePreview, 0, 20), vec![]);
    assert!(!table.is_resident(&2));
    assert!(table.is_resident(&1));
}

#[test]
fn visible_previews_name_only_preview_subscribers_of_a_live_execution() {
    let mut clock = Clock::default();
    let mut table = Table::new(Limits::default());
    let viewer = subscriber(1, 3);
    let neighbour = subscriber(2, 7);
    table.advance(viewer);
    table.advance(neighbour);
    request(&mut table, viewer, 10, Group::VisiblePreview, vec![]);
    request(&mut table, neighbour, 10, Group::Imminent, vec![]);
    let work = table.dispatch(clock.0).unwrap();
    assert_eq!(work.key, 10);

    let (key, previews) = table.visible_previews(work.attempt).unwrap();
    assert_eq!(*key, 10);
    assert_eq!(previews.collect::<Vec<_>>(), [viewer]);

    let attempt = work.attempt;
    finish(&mut table, &mut clock, work);
    assert!(
        table.visible_previews(attempt).is_none(),
        "finished execution"
    );

    request(&mut table, viewer, 20, Group::VisiblePreview, vec![]);
    let stuck = table.dispatch(clock.0).unwrap();
    assert_eq!(stuck.key, 20);
    assert!(table.visible_previews(stuck.attempt).is_some());
    table.quarantine(stuck.attempt).unwrap();
    assert!(
        table.visible_previews(stuck.attempt).is_none(),
        "a quarantined execution is detached from its job"
    );
}

#[test]
fn limits_admit_exactly_the_work_the_scheduler_accepts() {
    let limits = Limits::low_memory();
    let bytes = |input, scratch, output| Bytes {
        input,
        scratch,
        output,
    };
    let (visible, refine) = (Group::VisiblePreview, Group::VisibleRefinement);
    let cases = [
        // Foreground work has the decoded cache, and no more.
        (bytes(MIB, MIB, limits.decoded), 1, refine, true),
        (bytes(MIB, MIB, limits.decoded + 1), 1, refine, false),
        (bytes(0, 0, limits.prefetch + 1), 1, refine, true),
        (bytes(limits.input + 1, 0, 0), 1, visible, false),
        (bytes(0, limits.scratch + 1, 0), 1, visible, false),
        (bytes(u64::MAX, 1, 0), 1, visible, false),
        (bytes(MIB, MIB, MIB), 0, visible, false),
        (bytes(MIB, MIB, MIB), limits.workers, visible, true),
        (bytes(MIB, MIB, MIB), limits.workers + 1, visible, false),
        // Speculation keeps a worker free and fits the prefetch credit.
        (bytes(MIB, MIB, MIB), limits.workers, Group::Imminent, false),
        (bytes(0, 0, limits.prefetch), 1, Group::Imminent, true),
        (bytes(0, 0, limits.prefetch + 1), 1, Group::Imminent, false),
        // Thumbnails also fit their own pool.
        (bytes(0, 0, limits.background), 1, Group::Background, true),
        (
            bytes(0, 0, limits.background + 1),
            1,
            Group::Background,
            false,
        ),
    ];
    for (key, (bytes, cpu, group, expected)) in (0..).zip(cases) {
        assert_eq!(
            limits.admits(bytes, cpu, group),
            expected,
            "{bytes:?} on {cpu} workers as {group:?}"
        );
        let mut table = Table::new(limits);
        let reader = subscriber(1, 0);
        table.advance(reader);
        let subscription = table.subscribe(
            reader,
            key,
            Demand {
                group,
                deadline: Duration::ZERO,
                earliest: Duration::ZERO,
                after: vec![],
                distance: 0,
            },
            Work {
                data: key,
                device: Device::Local(1),
                service: 0,
                cpu,
                bytes,
            },
        );
        assert_eq!(
            !matches!(subscription, Subscription::TooLarge),
            expected,
            "the scheduler disagrees on {bytes:?} as {group:?}"
        );
    }
}
