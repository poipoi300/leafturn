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
