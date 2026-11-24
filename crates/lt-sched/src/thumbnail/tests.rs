use std::sync::atomic::Ordering;

use super::*;
use crate::still::{Dispatch, Publication};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Id {
    Page(u32),
    Thumb(ThumbnailKey<u8, u32>),
}

type Table = Scheduler<Id, u32, u32>;

fn thumb(source: u8, page: u32, revision: u64) -> Id {
    Id::Thumb(ThumbnailKey {
        source,
        page,
        revision,
        generation: 7,
    })
}

fn subscriber(owner: u64, epoch: u64) -> Subscriber {
    Subscriber { owner, epoch }
}

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

/// One thumbnail reserves 1 MiB of pixels and a little scratch, like a
/// 256 px BGRA thumbnail rounded up.
const SCALE: ScaleCost = ScaleCost {
    scratch: MIB / 2,
    output: MIB,
};

fn visible(distance: u8) -> Visible {
    Visible {
        distance,
        deadline: ms(u64::from(distance)),
    }
}

/// A thumbnail read from the disk cache on `device`.
fn stored(device: Device) -> Work<u32> {
    work(
        0,
        &Source::<u32>::Stored { jpeg: 20 * 1024 },
        (device, device),
        SCALE,
    )
}

fn ask(
    table: &mut Table,
    who: Subscriber,
    id: Id,
    distance: u8,
    device: Device,
) -> Subscription<u32> {
    request(table, who, id, visible(distance), stored(device))
}

fn page(
    table: &mut Table,
    who: Subscriber,
    number: u32,
    group: Group,
    device: Device,
    cpu: usize,
) -> Subscription<u32> {
    table.subscribe(
        who,
        Id::Page(number),
        Demand {
            group,
            deadline: ms(u64::from(number)),
            earliest: Duration::ZERO,
            after: Vec::new(),
            distance: 0,
        },
        Work {
            data: number,
            device,
            service: 1,
            cpu,
            bytes: Bytes {
                input: MIB,
                scratch: MIB,
                output: 4 * MIB,
            },
        },
    )
}

fn finish(table: &mut Table, work: &Dispatch<Id, u32>, bytes: u64) -> Option<Publication<u32>> {
    table.complete(work.attempt, ms(50), Some((work.data, bytes)))
}

fn request_foreground(table: &mut Table, who: Subscriber, id: Id) -> Subscription<u32> {
    table.subscribe(
        who,
        id,
        Demand {
            group: Group::VisiblePreview,
            ..demand(visible(0))
        },
        stored(Device::Memory),
    )
}

fn drain(table: &mut Table) -> Vec<Dispatch<Id, u32>> {
    std::iter::from_fn(|| table.dispatch(ms(1))).collect()
}

fn cancelled(work: &Dispatch<Id, u32>) -> bool {
    work.cancelled.load(Ordering::Acquire)
}

/// Runs one thumbnail request to completion and returns its lease.
fn make(
    table: &mut Table,
    who: Subscriber,
    id: Id,
    distance: u8,
    bytes: u64,
) -> Option<Lease<u32>> {
    table.advance(who);
    let scale = ScaleCost {
        output: bytes,
        ..SCALE
    };
    let source = Source::<u32>::Stored { jpeg: 20 * 1024 };
    let job = work(0, &source, (Device::Memory, Device::Memory), scale);
    assert!(matches!(
        request(table, who, id, visible(distance), job),
        Subscription::Waiting
    ));
    let work = table.dispatch(ms(1)).expect("the thumbnail is runnable");
    finish(table, &work, bytes).expect("current job").value
}

#[test]
fn thumbnail_demand_is_coalesced_bounded_and_cannot_delay_a_foreground_turn() {
    coalesced_across_concurrent_subscribers();
    foreground_is_never_delayed();
    memory_is_bounded_and_the_decode_pool_is_untouched();
    decodes_are_reused_before_a_page_is_decoded_again();
    late_results_and_revision_changes_are_dropped();
    pools_stay_isolated_and_credit_pressure_preempts();
}

fn coalesced_across_concurrent_subscribers() {
    let mut table = Table::new(ThumbnailBudget::default().limits(Limits::default()));
    let key = thumb(1, 7, 1);
    let windows = [subscriber(1, 1), subscriber(2, 1), subscriber(3, 1)];
    for window in windows {
        table.advance(window);
        assert!(matches!(
            ask(&mut table, window, key.clone(), 2, Device::Local(1)),
            Subscription::Waiting
        ));
    }
    // One execution serves all three windows.
    let work = table.dispatch(ms(1)).expect("one job");
    assert_eq!(work.key, key);
    assert_eq!(work.subscribers.len(), 3);
    assert!(table.dispatch(ms(1)).is_none(), "the key is not run twice");
    let published = finish(&mut table, &work, MIB).expect("current");
    assert_eq!(published.subscribers.len(), 3);
    let lease = published.value.expect("room in the background pool");

    // A window that asks later shares the same resident allocation.
    let late = subscriber(4, 1);
    table.advance(late);
    match ask(&mut table, late, key.clone(), 0, Device::Local(1)) {
        Subscription::Resident(shared) => assert!(shared.ptr_eq(&lease)),
        other => panic!("expected the shared result, got {other:?}"),
    }
    assert!(table.dispatch(ms(1)).is_none());

    // A thumbnail is charged to its own pool, not to the decode allocation.
    assert_eq!(table.background_resident(), (MIB, 1));
    assert_eq!(table.charged_bytes(), 0);

    // The budgets are PLAN §4.4's, and the low-memory profile scales them.
    let budget = ThumbnailBudget::default();
    assert_eq!(
        (budget.memory, budget.pages, budget.disk),
        (32 * MIB, 100, 1024 * MIB)
    );
    let low = ThumbnailBudget::low_memory();
    assert_eq!(
        (low.memory, low.pages, low.disk),
        (12 * MIB, 100, 512 * MIB)
    );
    assert_eq!(Limits::default().background, budget.memory);
    assert_eq!(Limits::low_memory().background, low.memory);
    let limits = low.limits(Limits::low_memory());
    assert_eq!(
        (limits.background, limits.background_entries),
        (12 * MIB, 100)
    );
    assert_eq!(limits.decoded, Limits::low_memory().decoded);
}

fn foreground_is_never_delayed() {
    // Background thumbnails leave one CPU slot to the foreground, whatever
    // the queue holds, and ask nothing of a local device's second read.
    let mut table = Table::new(Limits::default());
    let owner = subscriber(1, 1);
    table.advance(owner);
    for n in 0..8 {
        assert!(matches!(
            ask(&mut table, owner, thumb(1, n, 1), 1, Device::Memory),
            Subscription::Waiting
        ));
    }
    let running = drain(&mut table);
    assert_eq!(
        running.len(),
        3,
        "four CPU slots minus the reserved foreground permit"
    );
    assert!(running.iter().all(|work| matches!(work.key, Id::Thumb(_))));

    // A visible preview starts at once, in the slot the thumbnails left.
    let reader = subscriber(2, 1);
    table.advance(reader);
    assert!(matches!(
        page(
            &mut table,
            reader,
            100,
            Group::VisiblePreview,
            Device::Memory,
            1
        ),
        Subscription::Waiting
    ));
    let preview = table.dispatch(ms(1)).expect("the reserved permit is free");
    assert_eq!(preview.key, Id::Page(100));
    assert!(
        running.iter().all(|work| !cancelled(work)),
        "no thumbnail was asked to stop"
    );

    // When a slot frees, a later foreground turn ranks before the older
    // thumbnails, despite its later deadline.
    finish(&mut table, &running[0], MIB);
    assert!(matches!(
        page(
            &mut table,
            reader,
            101,
            Group::VisibleRefinement,
            Device::Memory,
            1
        ),
        Subscription::Waiting
    ));
    assert_eq!(
        table.dispatch(ms(1)).expect("foreground first").key,
        Id::Page(101)
    );
    assert!(
        table.dispatch(ms(1)).is_none(),
        "thumbnails wait: no spare slot is left"
    );

    // A thumbnail reading a local device leaves its second read to the turn.
    let mut table = Table::new(Limits::default());
    table.advance(owner);
    table.advance(reader);
    ask(&mut table, owner, thumb(1, 0, 1), 1, Device::Local(5));
    ask(&mut table, owner, thumb(1, 1, 1), 2, Device::Local(5));
    let reading = drain(&mut table);
    assert_eq!(reading.len(), 1, "one background read per local device");
    page(
        &mut table,
        reader,
        100,
        Group::VisiblePreview,
        Device::Local(5),
        1,
    );
    let preview = table
        .dispatch(ms(1))
        .expect("the second read is the turn's");
    assert_eq!(preview.key, Id::Page(100));
    assert!(!cancelled(&reading[0]));

    // A seek-sensitive device has one read. A turn that needs it asks the
    // thumbnail to stop, and runs as soon as the worker hands the slot back.
    let mut table = Table::new(Limits::default());
    table.advance(owner);
    table.advance(reader);
    ask(&mut table, owner, thumb(1, 0, 1), 1, Device::Serial(8));
    let background = table
        .dispatch(ms(1))
        .expect("an idle serial device takes thumbnails");
    page(
        &mut table,
        reader,
        100,
        Group::VisiblePreview,
        Device::Serial(8),
        1,
    );
    assert!(cancelled(&background), "the thumbnail is asked to stop");
    assert!(
        table.dispatch(ms(2)).is_none(),
        "the slot returns with the worker"
    );
    assert!(table.complete(background.attempt, ms(3), None).is_none());
    let turn = table.dispatch(ms(3)).expect("the turn takes the slot");
    assert_eq!(turn.key, Id::Page(100));
    finish(&mut table, &turn, 4 * MIB);
    let again = table
        .dispatch(ms(4))
        .expect("the thumbnail runs again afterwards");
    assert_eq!(again.key, thumb(1, 0, 1));
    assert_eq!(again.subscribers, vec![owner]);

    // Prefetch for the imminent turn is not a thumbnail and is left running.
    let mut table = Table::new(Limits::default());
    table.advance(owner);
    table.advance(reader);
    page(&mut table, owner, 50, Group::Imminent, Device::Serial(8), 1);
    let imminent = table.dispatch(ms(1)).expect("imminent work runs");
    page(
        &mut table,
        reader,
        100,
        Group::VisiblePreview,
        Device::Serial(8),
        1,
    );
    assert!(!cancelled(&imminent));

    // A codec that needs two slots takes them from the thumbnails.
    let mut table = Table::new(Limits::default());
    table.advance(owner);
    table.advance(reader);
    for n in 0..3 {
        ask(&mut table, owner, thumb(1, n, 1), 1, Device::Memory);
    }
    let running = drain(&mut table);
    assert_eq!(running.len(), 3);
    page(
        &mut table,
        reader,
        100,
        Group::VisiblePreview,
        Device::Memory,
        2,
    );
    assert!(
        running.iter().all(cancelled),
        "three slots plus two exceed four"
    );
    assert!(table.dispatch(ms(2)).is_none());
    for work in &running {
        table.complete(work.attempt, ms(3), None);
    }
    assert_eq!(
        table.dispatch(ms(3)).expect("both slots free").key,
        Id::Page(100)
    );
}

fn memory_is_bounded_and_the_decode_pool_is_untouched() {
    // A page the reader is looking at stays resident however many
    // thumbnails pass through the background pool.
    let budget = ThumbnailBudget {
        memory: 12 * MIB,
        pages: 100,
        disk: 512 * MIB,
    };
    let mut table = Table::new(budget.limits(Limits::low_memory()));
    let reader = subscriber(9, 1);
    table.advance(reader);
    page(
        &mut table,
        reader,
        1,
        Group::VisiblePreview,
        Device::Memory,
        1,
    );
    let shown = table.dispatch(ms(1)).expect("page");
    finish(&mut table, &shown, 4 * MIB);
    let charged = table.charged_bytes();
    assert_eq!(charged, 4 * MIB);

    // Bytes: 3 MiB thumbnails against a 12 MiB pool keep four.
    let window = subscriber(1, 1);
    for n in 0..10 {
        let lease = make(&mut table, window, thumb(1, n, 1), 3, 3 * MIB);
        assert!(lease.is_some(), "an unleased pool always has room");
        let (bytes, count) = table.background_resident();
        assert!(
            bytes <= 12 * MIB && count <= 4,
            "{bytes} bytes in {count} pages"
        );
    }
    assert_eq!(table.background_resident(), (12 * MIB, 4));
    assert_eq!(
        table.charged_bytes(),
        charged,
        "thumbnails never touch the decode pool"
    );
    assert!(table.is_resident(&Id::Page(1)));

    // A result bigger than the whole pool is not kept.
    let whole_pool = Source::<u32>::Stored { jpeg: 1 };
    let too_big = ScaleCost {
        output: 13 * MIB,
        ..SCALE
    };
    assert!(matches!(
        request(
            &mut table,
            window,
            thumb(1, 50, 1),
            visible(3),
            work(0, &whole_pool, (Device::Memory, Device::Memory), too_big)
        ),
        Subscription::TooLarge
    ));

    // Pages: the capacity counts results, as NeeView's ThumbnailPageCapacity
    // does, and the farthest from the viewport go first.
    let mut table = Table::new(ThumbnailBudget { pages: 5, ..budget }.limits(Limits::default()));
    table.advance(window);
    for distance in [5u8, 4, 3, 2, 1] {
        make(
            &mut table,
            window,
            thumb(1, u32::from(distance), 1),
            distance,
            MIB,
        )
        .unwrap();
    }
    assert_eq!(table.background_resident(), (5 * MIB, 5));
    make(&mut table, window, thumb(1, 0, 1), 0, MIB).unwrap();
    assert_eq!(table.background_resident(), (5 * MIB, 5));
    assert!(
        !table.is_resident(&thumb(1, 5, 1)),
        "the farthest page was evicted"
    );
    assert!(table.is_resident(&thumb(1, 1, 1)) && table.is_resident(&thumb(1, 0, 1)));

    // The cap can change while running, and evicts what no longer fits.
    table.set_background(3 * MIB, 3);
    assert_eq!(table.background_resident(), (3 * MIB, 3));
    assert!(table.is_resident(&thumb(1, 0, 1)) && table.is_resident(&thumb(1, 1, 1)));
    table.set_background(0, 0);
    assert_eq!(table.background_resident(), (0, 0));
    assert!(
        matches!(
            ask(&mut table, window, thumb(1, 9, 1), 0, Device::Memory),
            Subscription::TooLarge
        ),
        "a zero capacity keeps, and so makes, nothing"
    );

    // A thumbnail the UI still holds cannot be evicted. When everything is
    // held the new result is dropped rather than overshooting the cap.
    let mut table = Table::new(ThumbnailBudget { pages: 2, ..budget }.limits(Limits::default()));
    table.advance(window);
    let held: Vec<_> = (0..2)
        .map(|n| make(&mut table, window, thumb(1, n, 1), 1, MIB).unwrap())
        .collect();
    assert!(make(&mut table, window, thumb(1, 2, 1), 0, MIB).is_none());
    assert_eq!(table.background_resident(), (2 * MIB, 2));
    drop(held);
    assert!(make(&mut table, window, thumb(1, 3, 1), 0, MIB).is_some());
    assert_eq!(table.background_resident(), (2 * MIB, 2));

    // A thumbnail's own reservation is bounded too: a job whose credit cannot
    // fit the prefetch allowance is refused up front.
    let mut table = Table::new(Limits::low_memory());
    table.advance(window);
    let huge = Work {
        bytes: Bytes {
            input: MIB,
            scratch: 44 * MIB,
            output: MIB,
        },
        ..stored(Device::Memory)
    };
    assert!(matches!(
        request(&mut table, window, thumb(1, 1, 1), visible(1), huge),
        Subscription::TooLarge
    ));
}

fn decodes_are_reused_before_a_page_is_decoded_again() {
    let mut table = Table::new(Limits::default());
    let reader = subscriber(1, 1);
    let window = subscriber(2, 1);
    table.advance(reader);
    table.advance(window);
    // A 6000 x 4000 page costs a decode about 183 MiB of scratch and plane.
    let decode = DecodeCost {
        input: 8 * MIB,
        scratch: 90 * MIB,
        output: 92 * MIB,
    };

    // Not decoded, not stored: it needs the decode, which does not fit while
    // the scratch pool is that small.
    let cold = Source::choose(&table, Some(&Id::Page(7)), None, decode);
    assert!(matches!(cold, Source::Decode(_)));
    assert_eq!(
        cold.bytes(SCALE).scratch,
        90 * MIB + 92 * MIB + SCALE.scratch
    );
    assert!(matches!(
        request(
            &mut table,
            window,
            thumb(1, 7, 1),
            visible(1),
            work(7, &cold, (Device::Memory, Device::Local(1)), SCALE)
        ),
        Subscription::TooLarge
    ));

    // A stored thumbnail is cheaper than a decode: a small read, no plane.
    let on_disk = Source::choose(&table, Some(&Id::Page(7)), Some(30 * 1024), decode);
    assert!(matches!(on_disk, Source::Stored { jpeg: 30720 }));
    assert_eq!(on_disk.bytes(SCALE).input, 30 * 1024);
    assert_eq!(
        on_disk.device(Device::Local(2), Device::Local(1)),
        Device::Local(2)
    );
    assert!(matches!(
        request(
            &mut table,
            window,
            thumb(1, 7, 1),
            visible(1),
            work(7, &on_disk, (Device::Local(2), Device::Local(1)), SCALE)
        ),
        Subscription::Waiting
    ));
    table.cancel(window, &thumb(1, 7, 1));

    // Once the reader has the page decoded, the thumbnail scales that
    // resident plane: no read, no decode, and only the scaling's reservation.
    page(
        &mut table,
        reader,
        7,
        Group::VisiblePreview,
        Device::Local(1),
        1,
    );
    let shown = table
        .dispatch(ms(1))
        .expect("decode the page for the reader");
    finish(&mut table, &shown, 4 * MIB);
    let reuse = Source::choose(&table, Some(&Id::Page(7)), Some(30 * 1024), decode);
    let Source::Reuse(plane) = &reuse else {
        panic!("a resident decode is reused, got {reuse:?}");
    };
    assert_eq!(**plane, 7);
    assert_eq!(
        reuse.bytes(SCALE),
        Bytes {
            input: 0,
            scratch: SCALE.scratch,
            output: SCALE.output
        }
    );
    assert_eq!(
        reuse.device(Device::Local(2), Device::Local(1)),
        Device::Memory
    );
    assert_ne!(reuse.service(), on_disk.service());
    assert_ne!(on_disk.service(), cold.service());
    let before = table.charged_bytes();
    assert!(matches!(
        request(
            &mut table,
            window,
            thumb(1, 7, 1),
            visible(1),
            work(7, &reuse, (Device::Local(2), Device::Local(1)), SCALE)
        ),
        Subscription::Waiting
    ));
    let scaled = table.dispatch(ms(2)).expect("a memory-only job");
    assert_eq!(scaled.bytes.input, 0);
    assert_eq!(table.charged_bytes() - before, SCALE.scratch + SCALE.output);

    // Reusing the plane did not make it look wanted: peeking is not a use.
    drop(reuse);
    finish(&mut table, &scaled, MIB);
    assert!(table.is_resident(&Id::Page(7)));
}

fn late_results_and_revision_changes_are_dropped() {
    let budget = ThumbnailBudget {
        memory: 32 * MIB,
        pages: 3,
        disk: 512 * MIB,
    };
    let (a, b, c) = (subscriber(1, 1), subscriber(2, 1), subscriber(3, 1));
    let mut table = Table::new(budget.limits(Limits::default()));
    for who in [a, b, c] {
        table.advance(who);
    }

    // A window that moves on stops wanting its thumbnail. The job, once the
    // last window leaves, is cancelled, and its late result neither
    // publishes nor enters the pool.
    ask(&mut table, a, thumb(1, 5, 1), 1, Device::Memory);
    let running = table.dispatch(ms(1)).expect("running");
    table.advance(subscriber(1, 2));
    assert!(cancelled(&running));
    assert!(finish(&mut table, &running, MIB).is_none());
    assert_eq!(table.background_resident(), (0, 0));
    assert!(
        matches!(
            ask(&mut table, a, thumb(1, 5, 1), 1, Device::Memory),
            Subscription::Stale
        ),
        "the superseded generation cannot subscribe again"
    );
    let a = subscriber(1, 2);

    // Residents: one unleased and one leased of the old revision, and one of
    // another source, which a revision change must not touch.
    let old_free = make(&mut table, a, thumb(1, 3, 1), 4, MIB).unwrap();
    drop(old_free);
    let old_held = make(&mut table, a, thumb(1, 4, 1), 4, MIB).unwrap();
    let other = make(&mut table, a, thumb(2, 3, 1), 9, MIB).unwrap();
    assert_eq!(table.background_resident(), (3 * MIB, 3));

    // Two windows share a running job and one waits on a queued job.
    ask(&mut table, a, thumb(1, 5, 1), 1, Device::Memory);
    ask(&mut table, b, thumb(1, 5, 1), 1, Device::Memory);
    let running = table.dispatch(ms(2)).expect("running");
    assert_eq!(running.subscribers.len(), 2);
    ask(&mut table, c, thumb(1, 6, 1), 1, Device::Local(3));
    ask(&mut table, c, thumb(2, 6, 1), 1, Device::Local(3));

    // Source 1 changes to revision 2. Everything of revision 1 goes.
    let mut dropped = table.invalidate(|id| matches!(id, Id::Thumb(key) if key.is_stale(&1, 2)));
    dropped.sort_by_key(|(_, who)| who.len());
    assert_eq!(dropped.len(), 2);
    assert_eq!(dropped[0], (thumb(1, 6, 1), vec![c]));
    assert_eq!(dropped[1].0, thumb(1, 5, 1));
    assert_eq!(dropped[1].1.len(), 2);
    assert!(cancelled(&running), "the running job is asked to stop");
    assert!(
        !table.is_resident(&thumb(1, 3, 1)),
        "unleased results go at once"
    );
    assert!(
        table.is_resident(&thumb(2, 3, 1)),
        "other sources are untouched"
    );
    assert_eq!(table.background_resident(), (2 * MIB, 2));

    // The late result of revision 1 is dropped: no publication, no residency.
    assert!(finish(&mut table, &running, MIB).is_none());
    assert!(!table.is_resident(&thumb(1, 5, 1)));

    // A held result stays readable by its holder but is no longer served.
    assert_eq!(*old_held, 0);
    assert!(table.peek(&thumb(1, 4, 1)).is_none());
    assert!(matches!(
        ask(&mut table, b, thumb(1, 4, 1), 1, Device::Memory),
        Subscription::Stale
    ));

    // Revision 2 is a different key with a different job and attempt.
    ask(&mut table, b, thumb(1, 5, 2), 1, Device::Memory);
    let fresh = table.dispatch(ms(3)).expect("revision 2 runs");
    assert_eq!(fresh.key, thumb(1, 5, 2));
    assert_ne!(fresh.attempt, running.attempt);
    assert!(finish(&mut table, &fresh, MIB).unwrap().value.is_some());
    assert_eq!(table.background_resident(), (3 * MIB, 3));

    // Once released, the stale result is the first thing the pool gives up,
    // even though the other source's page is farther away.
    drop(old_held);
    ask(&mut table, b, thumb(1, 8, 2), 0, Device::Memory);
    let next = table.dispatch(ms(4)).expect("next thumbnail");
    assert!(finish(&mut table, &next, MIB).unwrap().value.is_some());
    assert_eq!(table.background_resident(), (3 * MIB, 3));
    assert!(
        table.is_resident(&thumb(2, 3, 1)),
        "{other:?} outlives the stale page"
    );
    assert!(table.is_resident(&thumb(1, 5, 2)) && table.is_resident(&thumb(1, 8, 2)));
}

fn pools_stay_isolated_and_credit_pressure_preempts() {
    let (reader, window) = (subscriber(1, 1), subscriber(2, 1));

    // A full decode allocation neither starves a thumbnail nor is evicted for
    // it: the thumbnail's output is charged to its own pool.
    let tight = Limits {
        decoded: 4 * MIB + MIB / 2,
        ..Limits::default()
    };
    let mut table = Table::new(tight);
    table.advance(reader);
    table.advance(window);
    page(
        &mut table,
        reader,
        1,
        Group::VisiblePreview,
        Device::Memory,
        1,
    );
    let shown = table.dispatch(ms(1)).expect("page");
    finish(&mut table, &shown, 4 * MIB);
    ask(&mut table, window, thumb(1, 1, 1), 1, Device::Memory);
    let made = table
        .dispatch(ms(2))
        .expect("the thumbnail does not wait for the decode pool");
    assert!(finish(&mut table, &made, MIB).unwrap().value.is_some());
    assert!(table.is_resident(&Id::Page(1)), "and evicts nothing");
    assert_eq!(table.background_resident(), (MIB, 1));

    // Scratch held by a thumbnail's decode is given back to a turn that needs it.
    let mut table = Table::new(Limits::default());
    table.advance(reader);
    table.advance(window);
    let decode = Source::<u32>::Decode(DecodeCost {
        input: MIB,
        scratch: 100 * MIB,
        output: 0,
    });
    request(
        &mut table,
        window,
        thumb(1, 1, 1),
        visible(1),
        work(0, &decode, (Device::Memory, Device::Memory), SCALE),
    );
    let thumbnail = table
        .dispatch(ms(1))
        .expect("the decode fits the prefetch allowance");
    let big_page = |number, group| {
        (
            number,
            Demand {
                group,
                deadline: ms(1),
                earliest: Duration::ZERO,
                after: Vec::new(),
                distance: 0,
            },
            Work {
                data: number,
                device: Device::Memory,
                service: 1,
                cpu: 1,
                bytes: Bytes {
                    input: MIB,
                    scratch: 60 * MIB,
                    output: 4 * MIB,
                },
            },
        )
    };
    let (number, queued, job) = big_page(7, Group::Imminent);
    table.subscribe(reader, Id::Page(number), queued, job);
    assert!(
        table.dispatch(ms(2)).is_none(),
        "scratch is short while the thumbnail decodes"
    );
    assert!(!cancelled(&thumbnail), "imminent prefetch does not preempt");
    let (_, promoted, _) = big_page(7, Group::VisiblePreview);
    assert!(table.promote_waiting(reader, &Id::Page(7), &promoted));
    assert!(
        cancelled(&thumbnail),
        "promoting the turn takes the scratch back"
    );
    table.complete(thumbnail.attempt, ms(3), None);
    assert_eq!(
        table.dispatch(ms(3)).expect("the turn runs").key,
        Id::Page(7)
    );

    // Resources a turn took back from thumbnails are the turn's: nothing from
    // the background starts in them while the turn still waits.
    let mut table = Table::new(Limits::default());
    table.advance(reader);
    table.advance(window);
    let heavy = Source::<u32>::Decode(DecodeCost {
        input: MIB,
        scratch: 50 * MIB,
        output: 0,
    });
    for n in 0..3 {
        request(
            &mut table,
            window,
            thumb(1, n, 1),
            visible(1),
            work(0, &heavy, (Device::Memory, Device::Memory), SCALE),
        );
    }
    let running = drain(&mut table);
    assert_eq!(
        running.len(),
        2,
        "the third does not fit beside two in the scratch pool"
    );
    let (number, turn, job) = big_page(8, Group::VisiblePreview);
    let job = Work {
        bytes: Bytes {
            scratch: 80 * MIB,
            ..job.bytes
        },
        ..job
    };
    table.subscribe(reader, Id::Page(number), turn, job);
    assert!(running.iter().all(cancelled));
    table.complete(running[0].attempt, ms(3), None);
    assert!(
        table.dispatch(ms(3)).is_none(),
        "one thumbnail still holds the scratch"
    );
    table.complete(running[1].attempt, ms(4), None);
    assert_eq!(
        table.dispatch(ms(4)).expect("the turn runs").key,
        Id::Page(8)
    );

    // A job that already runs does not take resources from thumbnails again.
    let mut table = Table::new(Limits::default());
    table.advance(reader);
    table.advance(window);
    page(
        &mut table,
        reader,
        1,
        Group::VisiblePreview,
        Device::Memory,
        1,
    );
    let turn = table.dispatch(ms(1)).expect("turn");
    request(
        &mut table,
        window,
        thumb(1, 1, 1),
        visible(1),
        stored(Device::Memory),
    );
    let background = table.dispatch(ms(2)).expect("thumbnail");
    table.advance(subscriber(5, 1));
    page(
        &mut table,
        subscriber(5, 1),
        1,
        Group::VisiblePreview,
        Device::Memory,
        1,
    );
    assert!(
        !cancelled(&background),
        "joining a running turn takes nothing"
    );
    finish(&mut table, &turn, MIB);

    // Lowering the cap while thumbnails run neither underflows nor admits more.
    let mut table = Table::new(Limits::default());
    table.advance(window);
    ask(&mut table, window, thumb(1, 1, 1), 1, Device::Local(4));
    ask(&mut table, window, thumb(1, 2, 1), 2, Device::Local(4));
    let first = table.dispatch(ms(1)).expect("one read at a time");
    table.set_background(0, 100);
    assert!(table.dispatch(ms(2)).is_none());
    assert!(finish(&mut table, &first, MIB).unwrap().value.is_none());
    assert!(table.dispatch(ms(3)).is_none(), "nothing fits a zero cap");

    // Prefetch allowance held by unseen imminent pages is not spent twice.
    let mut table = Table::new(Limits {
        prefetch: 7 * MIB,
        ..Limits::default()
    });
    table.advance(reader);
    table.advance(window);
    page(&mut table, reader, 1, Group::Imminent, Device::Memory, 1);
    let imminent = table.dispatch(ms(1)).expect("imminent page");
    finish(&mut table, &imminent, 4 * MIB);
    let costly = Source::<u32>::Decode(DecodeCost {
        input: 0,
        scratch: 4 * MIB,
        output: 0,
    });
    request(
        &mut table,
        window,
        thumb(1, 1, 1),
        visible(1),
        work(0, &costly, (Device::Memory, Device::Memory), SCALE),
    );
    assert!(
        table.dispatch(ms(2)).is_none(),
        "the allowance left is too small"
    );
    assert!(table.dispatch(ms(3)).is_none());

    // A thumbnail that a turn joins while it runs finds room in the decode
    // allocation for its result instead of overrunning it.
    let mut table = Table::new(Limits {
        decoded: 4 * MIB + MIB / 2,
        ..Limits::default()
    });
    table.advance(reader);
    table.advance(window);
    page(
        &mut table,
        reader,
        1,
        Group::VisiblePreview,
        Device::Memory,
        1,
    );
    let shown = table.dispatch(ms(1)).expect("page");
    finish(&mut table, &shown, 4 * MIB);
    ask(&mut table, window, thumb(1, 1, 1), 1, Device::Memory);
    let running = table.dispatch(ms(2)).expect("thumbnail");
    let joined = request_foreground(&mut table, reader, thumb(1, 1, 1));
    assert!(matches!(joined, Subscription::Waiting));
    let published = finish(&mut table, &running, MIB).expect("current");
    assert!(published.value.is_some());
    assert!(
        table.dispatch(ms(3)).is_none(),
        "the tables stay consistent"
    );

    // A page invalidated while leased is evicted first once released, ahead
    // of a valid page that was used longer ago.
    let two_pages = Limits {
        decoded: 10 * MIB,
        ..Limits::default()
    };
    let mut table = Table::new(two_pages);
    table.advance(reader);
    for number in [1, 2] {
        page(
            &mut table,
            reader,
            number,
            Group::VisiblePreview,
            Device::Memory,
            1,
        );
        let shown = table.dispatch(ms(1)).expect("page");
        finish(&mut table, &shown, 4 * MIB);
    }
    let held = table.peek(&Id::Page(2)).expect("resident");
    table.invalidate(|id| *id == Id::Page(2));
    drop(held);
    page(
        &mut table,
        reader,
        3,
        Group::VisiblePreview,
        Device::Memory,
        1,
    );
    table.dispatch(ms(2)).expect("room is made");
    assert!(table.is_resident(&Id::Page(1)));
    assert!(!table.is_resident(&Id::Page(2)));
}
