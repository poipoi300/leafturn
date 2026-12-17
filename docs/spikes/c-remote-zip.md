# Spike C follow-up · Distant seeks on remote ZIP books

[Spike C](c-archives.md) bounded bytes on distant seeks and cancelled promptly returning reads. It did not
measure a 40 ms round trip or a read that never returns. This report does both through the product ZIP path
(`lt-format-host` book → `lt-provider-zip` → a `ByteSource`), and records what the measurements forced into
the product. Issue [#34](https://github.com/poipoi300/leafturn/issues/34); the breakdown of a cold
1,000,000-entry seek, the first-page lane and bounded-window central-directory seeking are
[#102](https://github.com/poipoi300/leafturn/issues/102).

## What is simulated and what is real

| Lane | Medium | Real or simulated |
| --- | --- | --- |
| Shaped share | `lt_source::ShapedSource` over a local file, billed to a `Link` | **Simulated.** Each read costs one 40 ms round trip plus `bytes / 20 MiB/s` on a virtual clock. No jitter, reads of at most 1 MiB, one read in flight (pessimistic for a real share, where round trips overlap). Link time is exact and replays identically; the wall-clock work of opening, listing and decoding is measured and added. |
| Local disk | the file itself, with `posix_fadvise(DONTNEED)` requested before each seek | **Real file, eviction unverified.** NVMe behind ext4 (`/dev/nvme1n1p3`). The advice succeeds without proof that the pages left the cache, and `drop_caches` needs root, so this is "eviction requested", not a verified cold read. On tmpfs the harness reports "not evicted". |
| Interruptible mount | a gate the harness holds shut; a waiting read returns when the harness interrupts it | Simulated. |
| Uninterruptible mount | the same gate, ignoring the interrupt | Simulated. |
| Kernel-blocked mount | `read(2)` on a `UnixStream` whose peer says nothing | **Real kernel block.** The thread sits in the syscall; no flag wakes it. Ended by shutting the peer down. |
| SMB share, Windows, macOS | — | **Not run.** See [Not measured](#not-measured). |

Two fixtures, both generated in a scratch directory the harness creates and removes (it never touches a file
it did not make):

- **The distant-seek benchmark fixture:** 3,600 stored members of about 1 MiB each (a 3.5 GiB
  archive) with a 218 KiB directory. Twelve of the members, at seeded ordinals in the back three quarters,
  are real noise JPEGs at quality 90; the others are 1 MiB of filler that is never decoded.
- **Scaling rows:** stored noise PNGs of about 1 MiB among one-pixel PNGs, with 10,000, 100,000 and
  1,000,000 directory entries, to show how the directory behaves as entry counts grow.

A distant seek is a cold `Book::open_zip`, followed by `Book::seek_page` for one of the twelve pages by raw
member name (`(raw_name, 0)`, matching a remembered `PageSelector::Member`) before `finish_listing`, and a
preview decode through the reader's credit and retry path. Internally, `lt_provider_zip::seek_by_name` scans
central directories up to `SMALL_DIRECTORY_BYTES` (320 KiB) with `EntryIter` and searches larger byte-ordered
directories by bounded windows. A first-page open is a cold `Book::open_zip` and a preview decode of page 0
(a full-size page in every fixture), either from the rows the opening read, as the reader shows it, or after
`finish_listing`.

Reproduce: `cargo run --release -p lt-spike-c-remote-zip --bin remote-zip -- --scratch <dir on the disk under test> --entries 10000,100000,1000000 --samples 12 --edge 1024 --grace-ms 250`.
`cargo nextest run -p lt-spike-c-remote-zip` asserts the gate fixture's bytes and time (with small fillers, so
the archive is not gigabytes), bounded-window seeks on larger directories (including pixel-exact equality with
a finished listing), the cancel bound for stored and deflated members, and every blocked-mount outcome, using
the model's virtual time and a zero grace.

## Setup

AMD Ryzen 9 9950X3D (16 cores, 32 threads), Linux 7.3.8-zen1-1-zen (`x86_64`), `rustc 1.100.0`, release build,
one machine. Not a PLAN §12 reference machine. Each seek ran once per sampled page; PLAN asks for at least 50
repeats of short cold opens, so the p95 here is over 12 distinct pages, not a repeat distribution. Each
first-page lane is 12 cold opens of the same page.

Every current table under [Results](#results) comes from 5 cold runs of `./target/release/remote-zip --scratch target/bench-scratch --entries 10000,100000,1000000 --samples 12 --edge 1024 --grace-ms 250` on NVMe ext4
(`/dev/nvme1n1p3`), 1-minute load average 9.5–12.3 (background compilation/rendering ran during runs 1–3 and
resumed late in run 5; run 4 was quiet throughout); run 4 (the median run across the primary metrics) is
tabulated and 5-run medians and ranges are noted alongside. The historical full-directory rows in the breakdown come from 12 earlier ABBA runs on the
same machine (6 runs of `e804f04` and 6 with `e44d49d` reverted, load average 1.3–2.9). Link milliseconds replay
identically across runs; wall-clock CPU varies by at most a couple of milliseconds on quiet bounded-window paths
and by ~20–95 ms on the million-name whole-directory sort under background load. Against the 6 full-directory
runs, bounded-window cold p95 at 10k, 100k and 1M entries shifts with disjoint ranges (`p = 0.0043` by a
two-sided exact permutation Mann–Whitney U test).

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
  that follow, and drops each when used. Held members are keyed by central-directory extraction identity
  (local header offset, flags, method, CRC-32, sizes, raw name and local-name verification state) so both
  indexed and window-sought decodes reuse held bytes without allowing aliased offsets to skip validation.
  The bytes are the member's own but outside the scheduler's leases while they wait, so they are leased from a
  process-wide range pool (`lt_source::RANGE_POOL`, 16 MiB for all books and span caches together); a member the
  pool cannot spare is fetched again, after the book's own older members have been rotated out to make room. A
  retry that never comes leaves its member until the book closes or later refusals push it out. Beside the
  scheduler's 64 MiB of input credit this lets the reader hold up to 16 MiB more input-class memory than PLAN
  §4.4's 64 MiB; charging held members to a lease needs the reader's loop (#98) and is open. The harness decodes
  the way the reader does: the same credit functions, a 22 MiB scratch workspace and 4 MiB frame, and resubmission
  for each refusal.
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

### For #102

- **A member's local header comes with its first block.** On a sequential source the member was a 30-byte read
  for the local header and then its data. `ZipIndex::open_member_in_blocks` now reads the member in blocks of
  the host's remote chunk starting at the header, so the header, its name and the start of the data are one
  read, and later blocks keep that grid whatever sizes the caller reads in. A 1 MiB page is three reads
  instead of four: 40 ms off every page fetched from a share, the first page and distant seeks alike. Deflated
  members read the same blocks, so the configured chunk now bounds their reads too (it used to be the decoder's
  fixed 512 KiB buffer). The first block may reach `LOCAL_EXTRA_SLACK` (1 KiB) past a member whose local
  extra field is shorter than expected, so a member that fits one read stays one read when the local extra
  field is longer than the directory's.
- **A cold named seek into a large byte-ordered directory probes bounded windows instead of transferring every
  entry.** Up to `SMALL_DIRECTORY_BYTES` (320 KiB: the 64 KiB opening window plus `EntryIter`'s 256 KiB second
  window, covering `PLAN §12`'s 218 KiB gate archive), `lt_provider_zip::seek_by_name` scans with `EntryIter`
  (at most one extra read) and validates every entry up front. Above 320 KiB, `seek_by_name` reuses the cached
  opening prefix and end-record tail spans (`SpanCache`, zero extra reads when the end-record window holds at
  least 4 KiB of the directory tail, widening backward up to 256 KiB for oversized trailing entries or long
  archive comments) and runs a lower-bound byte-order name search over the central directory: mixed-radix
  interpolation (base 10 across aligned ASCII digit positions, base 256 elsewhere) alternating with bisection
  whenever a probe fails to halve the remaining span, fetching 64 KiB windows (widening to 256 KiB only when
  a single entry exceeds 64 KiB). Window resynchronization runs in linear time over the window buffer, accepting
  only a contiguous `PK\x01\x02` chain whose header fields, record boundaries and non-overlapping local spans
  all hold, and checking byte order inside every window and across bounds; `SeekEntry::open_member_in_blocks`
  cross-checks the local file header's filename inside the member's first block read at zero extra round trips.
  Any unsorted, irregular or inconclusive directory falls back automatically to `EntryIter` scanning so `None`
  is always exact. `lt-format-host` exposes this seam as `Book::seek_page(raw_name, duplicate)` before
  `finish_listing`, reusing the book's `SpanCache`, revision checks, cancellation guard and credit-retry hold
  pool.

## Results

### Distant seek

Simulated link: 40 ms round trip, 20 MiB/s, reads of at most 1024 KiB; time is virtual, decode is wall-clock.

| fixture | entries | directory KiB | member KiB | seeks | open + dir read KiB | member read KiB | total read KiB (max) | allowance KiB (min) | reads (open/dir/member) | directory reads (max) | preview edge px | cold p50 ms | cold p95 ms | prefetched p95 ms | bytes | cold p95 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | 218 | 1030 | 12 | 346 | 1031 | 1377 | 1760 | 3/1/3 | 1 | 1024 | 359 | 360 | 182 | pass | pass |
| scaling: stored PNG pages | 10000 | 605 | 1025 | 12 | 256 | 1025 | 1281 | 2143 | 3/1/3 | 1 | 1024 | 345 | 345 | 172 | pass | pass |
| scaling: stored PNG pages | 100000 | 6055 | 1025 | 12 | 256 | 1025 | 1281 | 7592 | 3/1/3 | 1 | 1024 | 345 | 345 | 172 | pass | pass |
| scaling: stored PNG pages | 1000000 | 60547 | 1025 | 12 | 256 | 1025 | 1281 | 62084 | 3/1/3 | 1 | 1024 | 345 | 345 | 172 | pass | pass |

Across the 5 runs, the cold p50 medians are **359 ms** (range 359–360 ms) on `PLAN §12` and **345 ms**
(345–345 ms in all 5 runs) at 10k, 100k and 1M entries; the cold p95 medians are **360 ms** (range 360–372 ms)
on `PLAN §12` and **345 ms** (345–347, 345–354 and 345–345 ms) at 10k, 100k and 1M entries, against 360, 409,
882 and 5,733 ms when waiting for the full directory (and 400, 449, 921 and 5,773 ms before the member-block
change). Prefetched p95 medians are **183 ms** (range 182–187 ms) on `PLAN §12` and **172 ms** (172–174,
172–181 and 172–173 ms) at 10k, 100k and 1M entries. Every sampled page decoded at **1024 px** preview edge
(confirming full target pages rather than 1-pixel fillers) with **directory reads (max) = 1** across all 12
distant targets in every run.

Bytes: every seek stays well inside the allowance. On `PLAN §12` (218 KiB ≤ 320 KiB), scanning the whole
directory spends 1,377 KiB against 1,760 KiB allowed (383 KiB headroom). Above 320 KiB, opening and locating
the distant entry spend **256 KiB** regardless of archive size (three 64 KiB opening reads — format head probe,
end record window, first directory window — plus one 64 KiB target directory window), bringing the
1,000,000-entry total read from 61,700 KiB down to **1,281 KiB** against a 62,084 KiB allowance.

Time: **every size passes the 1.5 s cold distant seek gate on the simulated reference share**, holding
**345 ms** cold p95 from 10,000 through 1,000,000 entries (4.3× headroom under 1,500 ms). Once the full
directory has been prefetched in the background, a distant seek costs only the three member reads plus decode:
172–183 ms.

Note on name distribution: the Spike C fixtures name entries `page-{ordinal:07}.ext` — byte-ordered and
uniformly spaced — which is the 1-probe best case for mixed-radix interpolation. On heavily skewed byte-ordered directories (e.g. quadratic name gaps tested in `lt-provider-zip`), alternating
bisection bounds the lookup to `2 * log2(directory / 64 KiB)` (~20 probes, ≤ 22 directory reads including end
record and head asserted in unit tests at 1M entries).
Archives whose central directory is not in raw byte order (including unpadded natural order such as
`page-2.png` before `page-10.png`) fall back to `EntryIter` full scanning and still pay full-directory transfer
(> 1.5 s at 1M entries).

### Where a cold distant seek's time goes

The median cold seek of each fixture. Link phases are `reads / round-trip ms / transfer ms`, where the
round-trip share is 40 ms per read and the transfer share the rest; CPU columns are wall-clock.

Before the member change (`e804f04` with `e44d49d` reverted, full-directory listing):

| fixture | entries | open | directory | member | round trips ms | transfer ms | open CPU ms | listing CPU ms | decode ms | total ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | 3 / 120 / 9 | 1 / 40 / 8 | 4 / 160 / 50 | 320 | 67 | 0.1 | 0.2 | 11.6 | 399 |
| scaling: stored PNG pages | 10000 | 3 / 120 / 9 | 2 / 80 / 26 | 4 / 160 / 50 | 360 | 86 | 0.1 | 0.6 | 1.9 | 448 |
| scaling: stored PNG pages | 100000 | 3 / 120 / 9 | 7 / 280 / 293 | 4 / 160 / 50 | 560 | 352 | 0.1 | 6.4 | 1.8 | 920 |
| scaling: stored PNG pages | 1000000 | 3 / 120 / 9 | 60 / 2400 / 2953 | 4 / 160 / 50 | 2680 | 3013 | 0.1 | 70.2 | 2.0 | 5765 |

With member-block reads and full-directory listing (`e804f04`):

| fixture | entries | open | directory | member | round trips ms | transfer ms | open CPU ms | listing CPU ms | decode ms | total ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | 3 / 120 / 9 | 1 / 40 / 8 | 3 / 120 / 50 | 280 | 67 | 0.1 | 0.3 | 11.7 | 359 |
| scaling: stored PNG pages | 10000 | 3 / 120 / 9 | 2 / 80 / 26 | 3 / 120 / 50 | 320 | 86 | 0.1 | 0.8 | 1.9 | 409 |
| scaling: stored PNG pages | 100000 | 3 / 120 / 9 | 7 / 280 / 293 | 3 / 120 / 50 | 520 | 352 | 0.1 | 7.7 | 1.9 | 882 |
| scaling: stored PNG pages | 1000000 | 3 / 120 / 9 | 60 / 2400 / 2953 | 3 / 120 / 50 | 2640 | 3013 | 0.1 | 82.8 | 2.2 | 5738 |

With bounded-window directory seek via `Book::seek_page` (current, run 4):

| fixture | entries | open | directory | member | round trips ms | transfer ms | open CPU ms | listing CPU ms | decode ms | total ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | 3 / 120 / 9 | 1 / 40 / 8 | 3 / 120 / 50 | 280 | 67 | 0.1 | 0.1 | 11.5 | 359 |
| scaling: stored PNG pages | 10000 | 3 / 120 / 9 | 1 / 40 / 3 | 3 / 120 / 50 | 280 | 63 | 0.1 | 0.1 | 1.9 | 345 |
| scaling: stored PNG pages | 100000 | 3 / 120 / 9 | 1 / 40 / 3 | 3 / 120 / 50 | 280 | 63 | 0.1 | 0.1 | 1.9 | 345 |
| scaling: stored PNG pages | 1000000 | 3 / 120 / 9 | 1 / 40 / 3 | 3 / 120 / 50 | 280 | 63 | 0.1 | 0.1 | 1.9 | 345 |

The million-entry seek across the three stages:

| share | before ms | full dir ms | windowed ms | what changed |
| --- | --- | --- | --- | --- |
| Directory transfer | 2,953 | 2,953 | 3 | 60,547 KiB full directory → one 64 KiB target window at 20 MiB/s (−2,950 ms) |
| Directory round trips | 2,400 | 2,400 | 40 | 60 directory reads → 1 window read, reusing cached opening head/tail spans (−2,360 ms) |
| Opening | 129 | 129 | 129 | 3 reads: the registry's 64 KiB head probe, the end record's window, the directory's first window |
| Member | 210 | 170 | 170 | 4 reads → 3 reads (local header + filename cross-check in block 0, then 2 × 512 KiB) |
| CPU | 72 | 85 | 2 | 83 ms full-directory parse/order → 0.1 ms window resync + 1.9 ms decode |
| **Total** | **5,765** | **5,738** | **345** | 5-run cold p95 median **345 ms** (range 345–345 ms), down from 5,733 ms |

Full-directory listing spent 5.35 s moving 59.1 MiB (`60,547 KiB`) across 60 serial reads (2.95 s of transfer
alone, already past 1.5 s even if an SMB or NFS client overlapped every round trip) plus ~80 ms parsing and
ordering all one million rows (`ZipIndex::open` 34 ms, `finish_listing` 46 ms). Bounded-window seeking removes
59 of the 60 directory reads, 59.07 MiB (`60,483 KiB`) of directory transfer and the full-directory parse from
the critical path of a cold named seek, leaving 7 reads total (280 ms of round trips, 63 ms of transfer and
2 ms of CPU).

### First page on the shaped share

| fixture | entries | order | opens | reads (open/dir/member) | read KiB | round trips ms | transfer ms | CPU ms (open/listing/decode, median) | cold p50 ms | cold p95 ms | same page once listed | cold p95 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | entry (opening prefix) | 12 | 3/0/3 | 1222 | 240 | 60 | 0.1 / 0.0 / 11.5 | 311 | 311 | yes | pass |
| PLAN §12: stored JPEG pages | 3600 | file name (opening prefix) | 12 | 3/0/3 | 1222 | 240 | 60 | 0.1 / 0.0 / 11.5 | 311 | 312 | yes | pass |
| PLAN §12: stored JPEG pages | 3600 | file name (whole directory) | 12 | 3/1/3 | 1376 | 280 | 67 | 0.1 / 0.8 / 11.5 | 360 | 360 | yes | pass |
| scaling: stored PNG pages | 10000 | entry (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 1.9 | 301 | 301 | yes | pass |
| scaling: stored PNG pages | 10000 | file name (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 1.9 | 301 | 302 | yes | pass |
| scaling: stored PNG pages | 10000 | file name (whole directory) | 12 | 3/2/3 | 1759 | 320 | 86 | 0.1 / 2.2 / 1.9 | 410 | 410 | yes | pass |
| scaling: stored PNG pages | 100000 | entry (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 1.9 | 301 | 302 | yes | pass |
| scaling: stored PNG pages | 100000 | file name (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 1.9 | 301 | 301 | yes | pass |
| scaling: stored PNG pages | 100000 | file name (whole directory) | 12 | 3/7/3 | 7208 | 520 | 352 | 0.1 / 21.9 / 2.0 | 896 | 897 | yes | pass |
| scaling: stored PNG pages | 1000000 | entry (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 2.0 | 302 | 302 | yes | pass |
| scaling: stored PNG pages | 1000000 | file name (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.2 / 0.0 / 2.0 | 302 | 302 | yes | pass |
| scaling: stored PNG pages | 1000000 | file name (whole directory) | 12 | 3/60/3 | 61700 | 2640 | 3013 | 0.1 / 220.5 / 2.1 | 5875 | 5881 | yes | over 1.5 s |

Across the 5 runs, the cold p95 median of the opening-prefix first page is **312 ms** (range 311–314 ms) in
entry order and **312 ms** (312–314 ms) in file-name order on `PLAN §12`, **301–302 ms** at 10k and 100k
entries, and **302 ms** at 1,000,000 entries (302–302 ms in entry order, 302–304 ms in file-name prefix order);
the whole-directory file-name comparator lane at 1,000,000 entries has a 5-run cold p95 median of **5,904 ms**
(range 5,880–5,976 ms).

**The reader already shows the first page without the directory.** `Book::open_zip` reads the end record and
the directory's first window, keeps the first hundred rows once one of them is a page
(`ZipIndex::open_prefix_until`), and publishes them as the book's order; `finish_listing` reads the rest later
and keeps the page shown, whose handle is its directory ordinal. The reader (`lt-ui` `ReadState`) sorts that
prefix as the book's settings ask, shows its first page, and only then lists the rest. A cold first page is
therefore six reads whatever the directory's size: **302 ms at a million entries**, against 1.5 s.

The exact semantics hold. Entry order's first page is the directory's first page row, which the prefix holds,
and every fixture's completed listing starts on the same occurrence (*same page once listed*). Duplicate names
stay distinct because pages are named by ordinal, and a page's locator (raw name and how many rows before it
share it) needs only the rows before it. Two cases can change after the full listing, as they could before
#102: under the `Auto` name policy a later invalid UTF-8 name can switch every unflagged name to the legacy
code page, which can change which rows are pages; and in file-name order the first name of the prefix need not
be the first of the book. In both the reader keeps the page it shows and moves it to its place in the completed
order (`a_prefix_that_misses_the_first_name_is_not_settled` measures the second). A first page that must be
proven globally first by name before showing anything still requires the whole directory: the *whole directory*
comparator lane, 5.90 s at a million entries.

**Why distant seeks jump by window instead of streaming to ordinal *k*.** Streaming `EntryIter` from entry 0 and
stopping at ordinal *k* still transfers `k × 62` bytes on the million-entry fixture: 1.79 s for the nearest
sampled page (ordinal 263,743), 4.6 s for the median one and 5.6 s for the farthest, holding 1.5 s only in the
first fifth of the book (up to ordinal ~208,000). Bounded-window probing (`seek_by_name`) instead jumps
straight to the target name's region in `[cd_offset, cd_offset + cd_size)`, paying 43 ms (one 64 KiB read) on
uniformly named byte-ordered directories and falling back to `EntryIter` when a directory is unsorted or its
windows cannot locate the requested occurrence.

### Cancellation on a source that returns

| members | chunk KiB | member fetch ms | cancels raised | ack median ms | ack worst ms |
| --- | --- | --- | --- | --- | --- |
| stored | 64 | 730 | 146 | 22 | 43 |
| stored | 128 | 410 | 82 | 23 | 45 |
| stored | 256 | 250 | 50 | 24 | 52 |
| stored | 512 | 170 | 34 | 29 | 64 |
| deflated | 512 | 170 | 34 | 29 | 64 |

A read in flight cannot be interrupted, so a cancel is acknowledged when the current read returns: at most
`round trip + chunk / bandwidth`. At the shipped 512 KiB chunk that bound is **65 ms** (40 ms plus 25 ms of
transfer); the sampled worst is 64 ms, for stored and deflated members alike (identical across all 5 runs).
With the local header read in the first block, a 1 MiB member fetch at 512 KiB is 170 ms (three reads). Chunks
of 64 and 128 KiB bring the acknowledgement under 50 ms (43 and 45 ms sampled) at the cost of 730 and 410 ms
instead of 170 ms per 1 MiB page; deflated members read the same configured blocks as stored ones
(`a_remote_member_reads_its_local_header_with_its_first_block`).
In [#157](https://github.com/poipoi300/leafturn/issues/157), the maintainer kept the shipped 512 KiB reads
and adopted a remote ZIP cancel budget of **within one read, ≤ 65 ms at the reference share**.
The 128 KiB reads needed for the solid-group target of ≤ 50 ms would make a page fetch 2.4× as slow
with the combined local-header read (410 ms versus 170 ms).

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
| 10000 | 12 | eviction requested (posix_fadvise DONTNEED; residency not verified) | 1537 | 4 | 10 |

Across the 5 runs on NVMe ext4, p50 median is **4 ms** (range 4–14 ms) and p95 median is **10 ms** (range
6–21 ms), reading at most 1,537 KiB per seek (a local `RandomAccess` file does not keep a `SpanCache`, so
opening plus `seek_by_name`'s head/tail/target windows and the 1,025 KiB member read 512 KiB of metadata rather
than the entire 605 KiB directory). Page-cache eviction is requested rather than verified; the point is only
that the local path is not the constraint, the share profile is.

## What NeeView 46.3 does here (read from source, commit `686a433`)

- `PreLoadSize` (`Config/PerformanceConfig.cs`, default 5, minimum 1) is the number of pages preloaded ahead in
  the reading direction: `BookPageLoader.RequestLoad` wraps it in a `BookLoadContext`, and each new request
  cancels the previous `CancellationTokenSource` (cooperatively, between pages). Leafturn's counterpart is the
  spread horizon within the prefetch byte allowance (PLAN §4.3). On a mount with one read slot, preloading is
  serial and yields to a foreground seek at the next chunk.
- `ZipArchive.OpenStreamInnerAsync` calls `ZipFile.Open(path)` per member (see
  [Spike C](c-archives.md#reference-behaviour-what-neeview-463-does-read-from-source-commit-686a433)), which
  parses the whole central directory again. On a share NeeView therefore pays directory plus member bytes for
  every page; Leafturn pays one bounded directory window on a cold distant named jump and the member alone once
  background listing finishes.
- NeeView has no stuck-mount handling in the source read: a blocked read blocks its worker. The quarantine
  here is an addition, not parity; no `archive.ZipArchive` row asks for it.

Nothing here is a capture of a running NeeView. Whether NeeView on SMB behaves as the source implies is for
the Windows captures of #19 (replayed under #80).

## Decision

| Criterion | Result |
| --- | --- |
| 1. Bytes ≤ member + directory + 512 KiB | **Pass** on PLAN's fixture (1,377 KiB against 1,760) and at 10k, 100k and 1M entries (1,281 KiB read against 2,143, 7,592 and 62,084 KiB allowed), measured through `Book::seek_page` and the reader's credit and retry path. |
| 2. p95 first preview ≤ 1.5 s | **Pass at every size for both cold first page and cold distant named seek** on the simulated reference share. **First page:** 312 ms on PLAN's fixture and 302 ms at 1M entries (opening prefix, entry and file-name order). **Distant seek:** 360 ms cold p95 median on PLAN's fixture (359 ms p50) and **345 ms** cold p50/p95 median at 10k, 100k and 1M entries (172–183 ms prefetched p95), holding the ≤ 1.5 s target at 1,000,000 entries without waiting for the 59.1 MiB (`60,547 KiB`) central directory. Only the comparator lane that demands a global file-name sort before showing page 0 (*file name, whole directory*) pays full-directory transfer (5.90 s median at 1M entries). |
| 3. Cancel acknowledgement | At the reference share with 512 KiB reads, the approved budget (#157) is within one read and ≤ 65 ms for stored and deflated members (64 ms worst sampled). Kernel-blocked: not acknowledged; the mount is quarantined after the grace and the read is dropped on return. Captured separately above. |
| 4. `blocked_zip_mount_keeps_foreground_work_available_elsewhere` | **Pass.** |

### Cold distant-seek budget (#102)

Maintainer direction on #102 keeps PLAN §12's **≤ 1.5 s p95 cold distant seek budget across all archive sizes**,
including 1,000,000-entry archives on the 40 ms / 20 MiB/s share, rather than relaxing the target above 12 MiB of
central directory. Bounded-window name seeking (`lt_provider_zip::seek_by_name` through `Book::seek_page`)
meets that budget at **345 ms** cold p95 (7 reads, 256 KiB of opening + directory I/O) on byte-ordered
directories while falling back cleanly to `EntryIter` scanning on small (≤ 320 KiB), unsorted or inconclusive
layouts. `Book::seek_page` resolves a known `(raw_name, duplicate)` member occurrence (such as a remembered
page resume via `PageSelector::Member`) before the listing finishes.

## Remembered page in the reader

The reader records a flat ZIP member's local header offset, CRC and size with its saved occurrence. On an
unchanged archive, the bounded lookup must match that evidence before the reader displays the preview. The
completed listing supplies the real ordinal and page count. A matching page can keep its preview while detail
and facing-page work proceed. Closing the window cancels subsequent directory reads once an in-flight read
returns.

Older records resolve through the completed listing and acquire physical evidence when the reader next saves
their position. A stale revision, a lookup that finds a different copy of a duplicate name, and a reset policy
that depends on the last page also use the completed listing. These cases can pay the full directory cost.

The headless app harness opens a fresh reader and simulated link for each sample. On the million-entry fixture
it alternates 12 stored 1024 px distant pages with 12 first-page opens. It measures wall time from opening the
window to painting its selected page, plus the 40 ms RTT and 20 MiB/s link charge for reads issued by then.
The harness holds the first uncached listing continuation to establish that the preview can paint independently
of listing completion. The fixture and local disk can be warm between samples. Each reader starts without a
cached directory or a prefetched page.

```sh
cargo test --locked --release -p lt-app --bin lt-app million_entry_remote_reader_resume_timings -- --ignored --nocapture
```

Five release runs on reader tree `ed67477e` measured these p95 times before integration with the later reader
changes. Each run has 12 cold samples per lane, and each lane stayed below 1,500 ms in all five runs.

| Reader path | Five run p95 times (ms) | Median p95 (ms) |
| --- | --- | ---: |
| Remembered distant page | 362.4, 362.7, 360.9, 362.1, 361.8 | 362.1 |
| First page | 321.0, 318.1, 318.4, 319.0, 317.5 | 318.4 |

The distant-page lane charged 342.6 ms of simulated link time at p95 in every run and used at most seven
uncached reads and 1,311,954 bytes per preview. The held continuation leaves ordinary listing contention
outside the timing window.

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
- **What the reader's quarantine does not watch.** Only the reads of a ZIP on a network mount are watched: they
  share one serial bucket, so a read in flight is that execution's. Opening a book, finishing its listing,
  `Book::seek_page` directory reads and `page.validate()`'s `stat` calls read the mount outside the decode
  service; a mount that is dead then holds that call until it answers, and the window can still be closed or
  replaced. Pages of a folder on a mount decode in this process and have no read guard; archives read through
  their own workers and have none either. A loose image on a mount is not watched either. A reload that arrives
  before the stall limit (or after an open that failed) finds nothing quarantined to retry, so its page is
  refused with the notice once the stuck read is quarantined, and a second reload retries. The stall limit is a
  choice, not a measurement: a wanted page's read may wait 5 s before the mount is called blocked (a slow link
  must not read as a dead one), against the 250 ms grace after a cancel; both are `MountPolicy` fields, with the
  50 ms poll. A region tile stuck on a mount is quarantined with its page, and is not announced until the reader
  turns to a page.
- **Skewed or unsorted 1M-entry shares.** The Spike C scaling fixtures use uniformly spaced byte-ordered names
  (`page-{ordinal:07}.ext`); skewed byte-ordered directories are covered by `lt-provider-zip` unit tests (≤ 22
  directory reads including end record and head asserted at 1M entries), and unsorted directories fall back to
  full scanning.
- **Repeats.** 12 distinct pages per fixture, not 50 cold repeats; 12 cold opens per first-page lane, repeated
  across 5 benchmark runs.

## Follow-ups

Open work from this report is tracked in GitHub issues (reader mount quarantine landed in #98):

- Real SMB share and Windows UNC verification: #99.
- Cold 1M-entry remote ZIPs (#102): the bounded lookup and reader integration cover remembered pages whose
  saved physical identity can be verified from the lookup. A large unsorted directory can require a full
  scan, and older reading records can require one completed open before the reader saves physical evidence.
