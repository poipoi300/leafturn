# Spike C follow-up · Distant seeks on remote ZIP books

[Spike C](c-archives.md) bounded bytes on distant seeks and cancelled promptly returning reads. It did not
measure a 40 ms round trip or a read that never returns. This report does both through the product ZIP path
(`lt-format-host` book → `lt-provider-zip` → a `ByteSource`), and records what the measurements forced into
the product. Issue [#34](https://github.com/poipoi300/leafturn/issues/34).

## What is simulated and what is real

| Lane | Medium | Real or simulated |
| --- | --- | --- |
| Shaped share | `lt_source::ShapedSource` over a local file, billed to a `Link` | **Simulated.** Each read costs one 40 ms round trip plus `bytes / 20 MiB/s` on a virtual clock. No jitter, reads of at most 1 MiB, one read in flight (pessimistic for a real share, where round trips overlap). Link time is exact and replays identically; the wall-clock work of opening, listing and decoding is measured and added. |
| Local disk | the file itself, with `posix_fadvise(DONTNEED)` requested before each seek | **Real file, eviction unverified.** NVMe behind ntfs3 (`/mnt/windows`). The advice succeeds without proof that the pages left the cache, and `drop_caches` needs root, so this is "eviction requested", not a verified cold read. On tmpfs the harness reports "not evicted". |
| Interruptible mount | a gate the harness holds shut; a waiting read returns when the harness interrupts it | Simulated. |
| Uninterruptible mount | the same gate, ignoring the interrupt | Simulated. |
| Kernel-blocked mount | `read(2)` on a `UnixStream` whose peer says nothing | **Real kernel block.** The thread sits in the syscall; no flag wakes it. Ended by shutting the peer down. |
| SMB share, Windows, macOS | — | **Not run.** See [Not measured](#not-measured). |

Two fixtures, both generated in a scratch directory the harness creates and removes (it never touches a file
it did not make):

- **PLAN §12's fixture** (`docs/council/astra-core.md`): 3,600 stored members of about 1 MiB each (a 3.5 GiB
  archive) with a 218 KiB directory. Twelve of the members, at seeded ordinals in the back three quarters,
  are real noise JPEGs at quality 90; the others are 1 MiB of filler that is never decoded.
- **Scaling rows:** stored noise PNGs of about 1 MiB among one-pixel PNGs, with 10,000, 100,000 and
  1,000,000 directory entries, to show how the directory dominates.

A seek is a cold `Book::open_zip`, `finish_listing` and a preview decode of one of the twelve pages.

Reproduce: `cargo run --release -p lt-spike-c-remote-zip --bin remote-zip -- --scratch <dir on the disk under test> --entries 10000,100000,1000000 --samples 12 --edge 1024 --grace-ms 250`.
`cargo nextest run -p lt-spike-c-remote-zip` asserts the gate fixture's bytes and time (with small fillers, so
the archive is not gigabytes), the cancel bound for stored and deflated members, and every blocked-mount
outcome, using the model's virtual time and a zero grace.

## Setup

AMD Ryzen 9 9950X3D (32 threads), Linux 7.3 (zen), release build, one machine, 1-minute load average 28–32
during the final run (wall-clock milliseconds are noisy; link milliseconds are not). Not a PLAN §12 reference
machine. Each seek ran once per sampled page; PLAN asks for at least 50 repeats of short cold opens, so the
p95 here is over 12 distinct pages, not a repeat distribution.

## Pass criteria (from the issue and PLAN §12)

1. Total bytes read ≤ member + directory + 512 KiB, for a distant seek on the share profile.
2. p95 first preview ≤ 1.5 s on the same profile.
3. Cancellation acknowledgement, on a source that returns, captured separately from the kernel-blocked case.
4. `lt-sched::blocked_zip_mount_keeps_foreground_work_available_elsewhere`: bounded permits, prompt cancel on
   an interruptible source, no stale publish and no unlimited retries on an uninterruptible one.

## Before: what the shipped reader did on the share

Measured at the parent commit's read path (64 KiB directory windows, 64 KiB member chunks, every read of the
directory repeated by the listing), 40 ms / 20 MiB/s, link time only (decode added about 5 ms). These ran on
the PNG scaling fixture before the JPEG fixture existed. Every seek in a row was identical, so one is shown.

| Fixture | Reads (open/dir/member) | Link time (open / dir / member) | Total | Gate |
| --- | --- | --- | --- | --- |
| 1,000 entries, 2 MiB PNG page | 4 / 2 / 34 | 172 / 86 / 1,460 ms | 1,718 ms | over 1.5 s |
| 10,000 entries, 1 MiB PNG page | 4 / 11 / 18 | 172 / 472 / 770 ms | 1,415 ms | passes by 85 ms |
| 100,000 entries, 2 MiB PNG page | 6 / 98 / 34 | 252 / 4,218 / 1,460 ms | 5,931 ms | over 1.5 s |

Bytes were already inside the allowance. Time was not: every 64 KiB read costs a full round trip, so a 2 MiB
member is 34 round trips and a 6 MiB directory 98.

## What changed

- **Windows grow on a sequential source.** `EntryIter` reads the directory 64 KiB, then 256 KiB, then 1 MiB at
  a time. The first window stays small so a book that wants only its first rows does not wait for a megabyte.
  A window never passes the directory's end.
- **Members are read 512 KiB at a time** (`lt_provider_zip::REMOTE_READ`), for stored members through the host's
  chunk loop and for deflated ones through the decoder's input buffer. A window never passes the member.
- **Opening and finishing the listing share what they fetched.** Opening reads the end record and the first
  directory window; finishing the listing read them again, and a directory whose first hundred names run past the
  first window was read three times (a review found 842 KB spent against a 739 KB allowance on such a ZIP). A
  `SpanCache` now holds the spans the opening fetched, on a sequential source only, until the listing is done.
  It never fetches ahead, so it can only lower the bytes served. It keeps at most 16 MiB (`SPAN_CACHE_BYTES`),
  enough for a hundred-entry prefix of 40 KB names, and leases what it keeps from the same 16 MiB range pool as the
  held members below; a prefix larger than either limit is read again.
- **A member refused for credit is held for its resubmission.** The reader reserves input credit before it knows the
  codec, and scratch before the decoder has described the image. A JPEG's metadata credit always exceeds the first
  input reservation, and a large progressive JPEG exceeds the first scratch lease; each refusal came after the whole
  member had been fetched, and the resubmitted job fetched it again (a review measured 2,464,415 bytes against
  1,802,565 allowed for one JPEG, and 9.9 MB against 5.4 MB for a progressive one needing both retries). On a sequential
  source the host now keeps the refused members, four at most per book and the oldest dropped first, for the jobs
  that follow, and drops each when used. The bytes are the member's own but outside the scheduler's leases while they
  wait, so they are leased from a process-wide range pool (`lt_source::RANGE_POOL`, 16 MiB for all books and span
  caches together); a member the pool cannot spare is fetched again, after the book's own older members have been
  rotated out to make room. A retry that never comes leaves its member until the book closes or later refusals push
  it out. Beside the scheduler's 64 MiB of input credit this lets the reader hold up to 16 MiB more input-class memory
  than PLAN §4.4's 64 MiB; charging held members to a lease needs the reader's loop (#98) and is open. The harness decodes the way the reader does: the
  same credit functions, a 22 MiB scratch workspace and 4 MiB frame, and resubmission for each refusal.
- **A cancel is seen at every read of a member**, not only between 512 KiB output chunks. A deflated member takes
  several input reads to fill one chunk and acknowledged a cancel after 129 ms; it now stops within one read.
- **A ZIP on a network mount takes the mount's single read slot** (`PageDecode::serial`), so a seek and the
  speculative pages behind it never run two distant reads at once. `lt_source::FileSource::seek_class` reports
  `Sequential` for NFS, SMB, SMB2, CIFS, Ceph, AFS, 9P and every FUSE mount (Linux `fstatfs`; a local FUSE disk
  loses a read slot, which costs speed only), for a UNC or remote drive path (Windows) and for a mount without
  `MNT_LOCAL` (macOS). Windows and macOS compile; only Linux ran.
- **The scheduler can quarantine a mount** (`Scheduler::quarantine`, `retry_device`, `reject_quarantined`): below.
  `ReadWatch` tracks each read in flight separately, so one read finishing never hides another that is stuck.

The 512 KiB choice is the sweep below: a smaller chunk acknowledges a cancel sooner and costs round trips.

## Results

### Distant seek

Simulated link: 40 ms round trip, 20 MiB/s, reads of at most 1024 KiB; time is virtual, decode is wall-clock.

| fixture | entries | directory KiB | member KiB | seeks | directory prefetch read KiB | member read KiB | total read KiB (max) | allowance KiB (min) | reads (open/dir/member) | cold p50 ms | cold p95 ms | prefetched p95 ms | bytes | cold p95 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | 218 | 1030 | 12 | 346 | 1031 | 1377 | 1760 | 3/1/4 | 401 | 403 | 226 | pass | pass |
| scaling: stored PNG pages | 10000 | 605 | 1025 | 12 | 733 | 1025 | 1759 | 2143 | 3/2/4 | 449 | 449 | 212 | pass | pass |
| scaling: stored PNG pages | 100000 | 6055 | 1025 | 12 | 6183 | 1025 | 7208 | 7592 | 3/7/4 | 923 | 927 | 213 | pass | pass |
| scaling: stored PNG pages | 1000000 | 60547 | 1025 | 12 | 60675 | 1025 | 61700 | 62084 | 3/60/4 | 5789 | 5792 | 213 | pass | over 1.5 s |

Bytes: every seek stays inside the allowance, with at least 383 KiB to spare at every size. The reader spends
about 130 KiB more than the member and the directory need: the registry's 64 KiB head probe and the end
record's 64 KiB window, each once.

Time: the gate fixture passes at **403 ms** cold p95 (226 ms once the directory is already fetched). The
100,000-entry directory (6 MiB) passes at 927 ms. A **cold** distant seek into a 1,000,000-entry archive (60 MiB of
directory) takes 5.8 s: the directory alone is 3.0 s of transfer at 20 MiB/s plus 60 round trips of up to 1 MiB,
so no read policy meets 1.5 s without the directory already fetched. The *prefetched* column is the seek once
the directory is in: 212–226 ms. The reader already lists the directory in the background after opening
(`finish_listing`); keeping that prefetch ahead of a jump is what holds the gate at a million entries, and it is
measured here only as the prefetched lane.

### Cancellation on a source that returns

| members | chunk KiB | member fetch ms | cancels raised | ack median ms | ack worst ms |
| --- | --- | --- | --- | --- | --- |
| stored | 64 | 770 | 154 | 22 | 43 |
| stored | 128 | 450 | 90 | 23 | 45 |
| stored | 256 | 290 | 58 | 24 | 52 |
| stored | 512 | 210 | 42 | 29 | 64 |
| deflated | 512 | 210 | 42 | 29 | 64 |

A read in flight cannot be interrupted, so a cancel is acknowledged when the current read returns: at most
`round trip + chunk / bandwidth`. At the shipped 512 KiB chunk that bound is **65 ms** (40 ms plus 25 ms of
transfer); the sampled worst is 64 ms, for stored and deflated members alike. Chunks of 64 and 128 KiB bring the
stored members' acknowledgement under 50 ms (43 and 45 ms sampled) and cost 770 and 450 ms instead of 210 ms for
a 1 MiB page. A deflated member keeps the decoder's 512 KiB input buffer, which is a constant, not the
configured chunk, so a 128 KiB policy would also have to shrink that buffer to promise 50 ms for both methods.
PLAN §12's "cancel acknowledged ≤ 50 ms" is a solid-group row; on this link it needs reads of 128 KiB or less at
2–4 times the member fetch time. Proposal, for sign-off (PLAN is unchanged): state the remote ZIP row as
"acknowledged within one read, ≤ 65 ms at the reference share".

### A blocked mount

| mount wait | page | decode stopped while blocked | quarantined after ms | subscribers failed | foreground decoded elsewhere | mount demand refused | stale publish | recoverable error | fresh decode after release |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| interruptible | cancelled | yes | - | 0 | - | - | no | no | yes |
| uninterruptible (gate) | wanted | no | 250 | 1 | yes | yes | no | yes | yes |
| uninterruptible (gate) | cancelled | no | 250 | 0 | yes | yes | no | no | yes |
| kernel-blocked (socket read) | wanted | no | 250 | 1 | yes | yes | no | yes | yes |
| kernel-blocked (socket read) | cancelled | no | 250 | 0 | yes | yes | no | no | yes |

`quarantined after` is real time from the reader moving on (cancelled) or from the start of the read (wanted) to
the watchdog's decision, with a 250 ms grace; it is the grace, since the harness checks the read watch
continuously. The stuck decode never stops by itself: the interruptible mount is the only one whose read
returns at the cancel. In the other four rows the scheduler frees the stuck worker's CPU and read slots, keeps
its byte credit (the kernel may still write into its buffers), fails the demand with a recoverable error where
the page was still wanted, refuses new demand for the mount immediately, and drops the late result when the read
finally returns. *Foreground decoded elsewhere* runs a real decode of the same page from the disk copy on
another worker while the mount is stuck; *fresh decode after release* reopens the book through a new read path
once the stuck read has gone and decodes the page again.
`lt-sched::blocked_zip_mount_keeps_foreground_work_available_elsewhere` adds the bounds the end-to-end run does
not repeat: two workers and two stuck mounts still leave a third mount and the local disk running; a retry runs
one replacement, which, if also stuck, closes the mount after two stuck workers (`MAX_BLOCKED_PER_DEVICE`),
never a third execution; overlapping retries are counted together with every read in flight, a reopened
mount starts no read while stuck workers elsewhere (`MAX_BLOCKED_TOTAL`, four) and the reads in flight could fill
the total, and it offers only the slots its own cap leaves (fresh demand on a mount with no stuck worker is never
refused, so the total bounds what retries add, not every mount's first stuck worker); a
replacement's pixels survive the stuck read's late result; and a job another subscriber can still run on a
healthy device is kept when only one subscriber's mount is quarantined.

### Straight from the local disk

| entries | seeks | page cache before each seek | max bytes read KiB | p50 ms | p95 ms |
| --- | --- | --- | --- | --- | --- |
| 10000 | 12 | eviction requested (posix_fadvise DONTNEED; residency not verified) | 1951 | 7 | 20 |

The same seek reads the same 1,951 KiB (a local file is not cached, so the end record and first window are read
twice) and returns within the milliseconds in the table. The page cache was requested to be evicted, not verified;
the point is only that the local path is not the constraint, the share profile is.

## What NeeView 46.3 does here (read from source, commit `686a433`)

- `PreLoadSize` (`Config/PerformanceConfig.cs`, default 5, minimum 1) is the number of pages preloaded ahead in
  the reading direction: `BookPageLoader.RequestLoad` wraps it in a `BookLoadContext`, and each new request
  cancels the previous `CancellationTokenSource` (cooperatively, between pages). Leafturn's counterpart is the
  spread horizon within the prefetch byte allowance (PLAN §4.3). On a mount with one read slot, preloading is
  serial and yields to a foreground seek at the next chunk.
- `ZipArchive.OpenStreamInnerAsync` calls `ZipFile.Open(path)` per member (see
  [Spike C](c-archives.md#reference-behaviour-what-neeview-463-does-read-from-source-commit-686a433)), which
  parses the whole central directory again. On a share NeeView therefore pays directory plus member bytes for
  every page; Leafturn pays that once for the first distant seek and the member alone afterwards.
- NeeView has no stuck-mount handling in the source read: a blocked read blocks its worker. The quarantine
  here is an addition, not parity; no `archive.ZipArchive` row asks for it.

Nothing here is a capture of a running NeeView. Whether NeeView on SMB behaves as the source implies is for
the Windows captures of #19 (replayed under #80).

## Decision

| Criterion | Result |
| --- | --- |
| 1. Bytes ≤ member + directory + 512 KiB | **Pass** on PLAN's fixture (1,377 KiB against 1,760) and at 10k, 100k and 1M entries; ≥ 383 KiB headroom, measured through the reader's credit and retry path. |
| 2. p95 first preview ≤ 1.5 s | **Pass** on PLAN's fixture (403 ms) and at 10k (449 ms) and 100k (927 ms) entries, including the wall-clock work of opening, listing and decoding. **Fails cold at 1M entries** (5.8 s); passes prefetched (213 ms). Simulated link. |
| 3. Cancel acknowledgement | Source that returns: within one read, ≤ 65 ms by the model (64 ms sampled), stored and deflated. Kernel-blocked: not acknowledged; the mount is quarantined after the grace and the read is dropped on return. Captured separately above. |
| 4. `blocked_zip_mount_keeps_foreground_work_available_elsewhere` | **Pass.** |

## Not measured

- **SMB and real latency.** No share was available and the rules forbid a real network service. The share is the
  simulated link above. A run on a real SMB mount, on Windows and Linux (cifs), is open: #99.
- **Windows and macOS.** `FileSource::seek_class` for UNC paths, remote drive letters and `MNT_LOCAL` compiles on
  both targets and never ran; the kernel-blocked lane is Unix only (the socket pair): #99.
- **Quarantine is per volume.** A ZIP on a mount and a loose file on the same mount share one verdict and one
  per-mount cap of two stuck workers (a read-slot class is not a mount). The cap holds from the first quarantine on;
  before it each class fills its own slots, so up to three reads (one serial, two local) of a volume that has both
  can be in flight, and stuck, at once. Two mounts that the OS gives one volume
  identity are treated as one.
- **Verified cold NVMe.** `drop_caches` was not available and residency was not checked.
- **NeeView on a share:** needs the Windows captures of #19 (and the replay of #80).
- **What the reader's quarantine does not watch.** Only reads through a source on a network mount are watched: a
  ZIP's, and a loose image's. Opening a book, finishing its listing and `page.validate()`'s `stat` calls read the
  mount outside the decode service; a mount that is dead then holds that call until it answers, and the window
  can still be closed or replaced. Pages of a folder on a mount decode in this process and have no read guard;
  archives read through their own workers and have none either. A loose image's blocked read reaches the reader as
  a provider error, so only a ZIP page shows the retry notice. A reload that arrives before the stall limit
  (or after an open that failed) finds nothing quarantined to retry, so its page is refused with the notice once
  the stuck read is quarantined, and a second reload retries. The stall limit is a choice, not a measurement: a
  wanted page's read may wait 5 s before the mount is called blocked (a slow link must not read as a dead one),
  against the 250 ms grace after a cancel; both are `MountPolicy` fields, with the 50 ms poll. A region tile
  stuck on a mount is quarantined with its page, and is not announced until the reader turns to a page.
- **Repeats.** 12 distinct pages per fixture, not 50 cold repeats.

## Follow-ups

| Owner | Item | Closes when |
| --- | --- | --- |
| ~~`lt-ui` after #33~~ | #98, done: every watched worker (a ZIP or image on a network mount) runs on a thread of its own; the decode service polls its `ReadGuard` and quarantines a stuck mount, fails its subscribers and queued demand with a "retry / open elsewhere" notice, and `book.reload` retries it and reopens the book through a fresh watch | the scenario in `blocked.rs` passes through the reader's own loop: `lt-app`'s `a_mount_that_stops_answering_is_quarantined_and_a_retry_recovers` |
| Windows | #99: run this report against an SMB share and a UNC path; verify `seek_class` and the Windows quarantine behaviour | the shaped and real SMB rows agree or the model is corrected |
| Reader | Keep directory prefetch ahead of a jump for million-entry archives | the cold 1M row meets 1.5 s whenever the book has been open for 3 s |
| Maintainer | Decide the remote ZIP cancel row (≤ 65 ms at 512 KiB reads, or ≤ 50 ms at 128 KiB reads with a matching decoder buffer) | PLAN §12 states it |
