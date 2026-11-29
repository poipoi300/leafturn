# Spike C follow-up · Distant seeks on remote ZIP books

[Spike C](c-archives.md) bounded bytes on distant seeks and cancelled promptly returning reads. It did not
measure a 40 ms round trip or a read that never returns. This report does both through the product ZIP path
(`lt-format-host` book → `lt-provider-zip` → a `ByteSource`), and records what the measurements forced into
the product. Issue [#34](https://github.com/poipoi300/leafturn/issues/34); the breakdown of a cold
1,000,000-entry seek and the first-page lane are [#102](https://github.com/poipoi300/leafturn/issues/102).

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

- **The distant-seek benchmark fixture:** 3,600 stored members of about 1 MiB each (a 3.5 GiB
  archive) with a 218 KiB directory. Twelve of the members, at seeded ordinals in the back three quarters,
  are real noise JPEGs at quality 90; the others are 1 MiB of filler that is never decoded.
- **Scaling rows:** stored noise PNGs of about 1 MiB among one-pixel PNGs, with 10,000, 100,000 and
  1,000,000 directory entries, to show how the directory dominates.

A seek is a cold `Book::open_zip`, `finish_listing` and a preview decode of one of the twelve pages. A
first-page open is a cold `Book::open_zip` and a preview decode of page 0 (a full-size page in every fixture),
either from the rows the opening read, as the reader shows it, or after `finish_listing`.

Reproduce: `cargo run --release -p lt-spike-c-remote-zip --bin remote-zip -- --scratch <dir on the disk under test> --entries 10000,100000,1000000 --samples 12 --edge 1024 --grace-ms 250`.
`cargo nextest run -p lt-spike-c-remote-zip` asserts the gate fixture's bytes and time (with small fillers, so
the archive is not gigabytes), the cancel bound for stored and deflated members, and every blocked-mount
outcome, using the model's virtual time and a zero grace.

## Setup

AMD Ryzen 9 9950X3D (32 threads), Linux 7.3 (zen), release build, one machine. Not a PLAN §12 reference
machine. Each seek ran once per sampled page; PLAN asks for at least 50 repeats of short cold opens, so the
p95 here is over 12 distinct pages, not a repeat distribution. Each first-page lane is 12 cold opens of the
same page.

The #102 numbers (every table under [Results](#results) except the local-disk lane) come from 12 runs of the
reproduce command with `--entries 10000,100000,1000000`, fixtures on tmpfs, 1-minute load average 1.3–2.9:
6 runs of the commit that adds the breakdown (`e804f04`; the measured build also had an unreachable
empty-read guard in `Blocks::read`, removed since) and 6 of the same tree with the member change
(`e44d49d`) reverted, in ABBA order. Link milliseconds replay exactly; the wall-clock share varies by a few
milliseconds between runs (up to 100 ms for the million-name sort). Every link-time difference below is the
same in all 12 runs, and every cold p95 shift is significant by a two-sided permutation rank-sum test
(p = 0.002, ranges disjoint) except the million-entry file-name lane (p = 0.06), whose sort noise is larger
than the 40 ms. The first #34 run had a load average of 28–32.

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
- **Nothing else was overhead worth cutting.** The breakdown below puts the rest of the non-transfer time in
  round trips the link model charges for each 1 MiB read, and 80 ms in CPU work at a million entries.

## Results

### Distant seek

Simulated link: 40 ms round trip, 20 MiB/s, reads of at most 1024 KiB; time is virtual, decode is wall-clock.

| fixture | entries | directory KiB | member KiB | seeks | directory prefetch read KiB | member read KiB | total read KiB (max) | allowance KiB (min) | reads (open/dir/member) | cold p50 ms | cold p95 ms | prefetched p95 ms | bytes | cold p95 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | 218 | 1030 | 12 | 346 | 1031 | 1377 | 1760 | 3/1/3 | 359 | 360 | 182 | pass | pass |
| scaling: stored PNG pages | 10000 | 605 | 1025 | 12 | 733 | 1025 | 1759 | 2143 | 3/2/3 | 409 | 409 | 172 | pass | pass |
| scaling: stored PNG pages | 100000 | 6055 | 1025 | 12 | 6183 | 1025 | 7208 | 7592 | 3/7/3 | 882 | 882 | 172 | pass | pass |
| scaling: stored PNG pages | 1000000 | 60547 | 1025 | 12 | 60675 | 1025 | 61700 | 62084 | 3/60/3 | 5738 | 5739 | 172 | pass | over 1.5 s |

One run of the after side; the medians of the 6 runs' cold p95 are 360, 409, 882 and 5,733 ms, against 400,
449, 921 and 5,773 ms before the member change.

Bytes: every seek stays inside the allowance, with at least 383 KiB to spare at every size. The reader spends
about 130 KiB more than the member and the directory need: the registry's 64 KiB head probe and the end
record's 64 KiB window, each once.

Time: the gate fixture passes at **360 ms** cold p95 (182 ms once the directory is already fetched). The
100,000-entry directory (6 MiB) passes at 882 ms. A **cold** distant seek into a 1,000,000-entry archive (60 MiB
of directory) takes 5.7 s, because it waits for the whole directory; the breakdown below says where that goes.
The *prefetched* column is the seek once the directory is in: 172–182 ms. The reader already lists the
directory in the background after opening (`finish_listing`); keeping that prefetch ahead of a jump is what
holds the gate at a million entries.

### Where a cold distant seek's time goes

The median cold seek of each fixture. Link phases are `reads / round-trip ms / transfer ms`, where the
round-trip share is 40 ms per read and the transfer share the rest; CPU columns are wall-clock.

Before the member change (`e804f04` with `e44d49d` reverted):

| fixture | entries | open | directory | member | round trips ms | transfer ms | open CPU ms | listing CPU ms | decode ms | total ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | 3 / 120 / 9 | 1 / 40 / 8 | 4 / 160 / 50 | 320 | 67 | 0.1 | 0.2 | 11.6 | 399 |
| scaling: stored PNG pages | 10000 | 3 / 120 / 9 | 2 / 80 / 26 | 4 / 160 / 50 | 360 | 86 | 0.1 | 0.6 | 1.9 | 448 |
| scaling: stored PNG pages | 100000 | 3 / 120 / 9 | 7 / 280 / 293 | 4 / 160 / 50 | 560 | 352 | 0.1 | 6.4 | 1.8 | 920 |
| scaling: stored PNG pages | 1000000 | 3 / 120 / 9 | 60 / 2400 / 2953 | 4 / 160 / 50 | 2680 | 3013 | 0.1 | 70.2 | 2.0 | 5765 |

After (`e804f04`):

| fixture | entries | open | directory | member | round trips ms | transfer ms | open CPU ms | listing CPU ms | decode ms | total ms |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | 3 / 120 / 9 | 1 / 40 / 8 | 3 / 120 / 50 | 280 | 67 | 0.1 | 0.3 | 11.7 | 359 |
| scaling: stored PNG pages | 10000 | 3 / 120 / 9 | 2 / 80 / 26 | 3 / 120 / 50 | 320 | 86 | 0.1 | 0.8 | 1.9 | 409 |
| scaling: stored PNG pages | 100000 | 3 / 120 / 9 | 7 / 280 / 293 | 3 / 120 / 50 | 520 | 352 | 0.1 | 7.7 | 1.9 | 882 |
| scaling: stored PNG pages | 1000000 | 3 / 120 / 9 | 60 / 2400 / 2953 | 3 / 120 / 50 | 2640 | 3013 | 0.1 | 82.8 | 2.2 | 5738 |

The million-entry seek, before → after:

| share | before ms | after ms | what it is |
| --- | --- | --- | --- |
| Directory transfer | 2,953 | 2,953 | 60,547 KiB at 20 MiB/s |
| Directory round trips | 2,400 | 2,400 | 60 reads: windows of 64 KiB (opening), 256 KiB, then 1 MiB, the most one read takes |
| Opening | 129 | 129 | 3 reads: the registry's 64 KiB head probe, the end record's window, the directory's first window |
| Member | 210 | 170 | 4 reads (local header, then 3 × 512 KiB) → 3 (header with the first block) |
| CPU | 72 | 85 | listing 70 → 83 ms (the same code; it ran 69–85 ms across the runs of both sides), decode 2, opening 0.1 |
| **Total** | **5,765** | **5,738** | the 5.8 s of #34; the median cold p95 over 6 runs is 5,773 → 5,733 ms |

So the 2.8 s beyond the directory's transfer was 2.68 s of round trips (67 reads at 40 ms) and about 75 ms of
CPU. The CPU split comes from timing the same steps on the local file (7 runs, release): `ZipIndex::open`
parses the million rows in 34 ms, the listing's filtering and order (`finish_listing`) adds 46 ms, and a
file-name sort another 145 ms. None of it is worth a change against 5.7 s: removing all of it would save
1.4%. The 40 ms the member change cut was the only round trip the reader spent that the bytes did not force.

The 60 directory round trips are the model's: it takes at most 1 MiB per read, the product's own
`lt_source::MAX_READ_AT`, with one read in flight. A real SMB or NFS client keeps several reads in flight, so
on a real share the directory's round trips would overlap; that is #99's measurement. Even with every round
trip removed, the transfer alone (2.95 s for the directory) misses 1.5 s.

### First page on the shaped share

| fixture | entries | order | opens | reads (open/dir/member) | read KiB | round trips ms | transfer ms | CPU ms (open/listing/decode, median) | cold p50 ms | cold p95 ms | same page once listed | cold p95 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| PLAN §12: stored JPEG pages | 3600 | entry (opening prefix) | 12 | 3/0/3 | 1222 | 240 | 60 | 0.1 / 0.0 / 11.9 | 312 | 312 | yes | pass |
| PLAN §12: stored JPEG pages | 3600 | file name (opening prefix) | 12 | 3/0/3 | 1222 | 240 | 60 | 0.1 / 0.0 / 11.7 | 311 | 312 | yes | pass |
| PLAN §12: stored JPEG pages | 3600 | file name (whole directory) | 12 | 3/1/3 | 1376 | 280 | 67 | 0.1 / 0.8 / 11.6 | 360 | 360 | yes | pass |
| scaling: stored PNG pages | 10000 | entry (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 1.8 | 301 | 301 | yes | pass |
| scaling: stored PNG pages | 10000 | file name (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 1.9 | 301 | 301 | yes | pass |
| scaling: stored PNG pages | 10000 | file name (whole directory) | 12 | 3/2/3 | 1759 | 320 | 86 | 0.1 / 2.2 / 1.8 | 410 | 410 | yes | pass |
| scaling: stored PNG pages | 100000 | entry (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 1.9 | 301 | 301 | yes | pass |
| scaling: stored PNG pages | 100000 | file name (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 1.9 | 301 | 301 | yes | pass |
| scaling: stored PNG pages | 100000 | file name (whole directory) | 12 | 3/7/3 | 7208 | 520 | 352 | 0.1 / 21.9 / 2.0 | 896 | 897 | yes | pass |
| scaling: stored PNG pages | 1000000 | entry (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 2.0 | 302 | 302 | yes | pass |
| scaling: stored PNG pages | 1000000 | file name (opening prefix) | 12 | 3/0/3 | 1217 | 240 | 59 | 0.1 / 0.0 / 2.0 | 302 | 302 | yes | pass |
| scaling: stored PNG pages | 1000000 | file name (whole directory) | 12 | 3/60/3 | 61700 | 2640 | 3013 | 0.2 / 238.4 / 2.4 | 5894 | 5975 | yes | over 1.5 s |

One run of the after side; across the 6 runs the median cold p95 of the entry-order first page is 302 ms at
a million entries (342 ms before the member change), and of the whole-directory file-name lane 5,881 ms
(5,928 before).

**The reader already shows the first page without the directory.** `Book::open_zip` reads the end record and
the directory's first window, keeps the first hundred rows once one of them is a page
(`ZipIndex::open_prefix_until`), and publishes them as the book's order; `finish_listing` reads the rest later
and keeps the page shown, whose handle is its directory ordinal. The reader (`lt-ui` `ReadState`) sorts that
prefix as the book's settings ask, shows its first page, and only then lists the rest. A cold first page is
therefore six reads whatever the directory's size: **302 ms at a million entries**, against 1.5 s. The 5.8 s
of #34 is the distant seek, which lists the whole directory first by construction.

The exact semantics hold. Entry order's first page is the directory's first page row, which the prefix holds,
and every fixture's completed listing starts on the same occurrence (*same page once listed*). Duplicate names
stay distinct because pages are named by ordinal, and a page's locator (raw name and how many rows before it
share it) needs only the rows before it. Two cases can change after the full listing, as they could before
#102: under the `Auto` name policy a later invalid UTF-8 name can switch every unflagged name to the legacy
code page, which can change which rows are pages; and in file-name order the first name of the prefix need not
be the first of the book. In both the reader keeps the page it shows and moves it to its place in the completed
order (`a_prefix_that_misses_the_first_name_is_not_settled` measures the second). A first page that must be the
book's first by name needs the whole directory: the *whole directory* lane, 5.9 s at a million entries.

**A distant seek cannot stop at its page in a useful way.** In entry order the page at ordinal *k* needs only
the directory through row *k*. On the million-entry fixture (62 bytes a row) that is 1.79 s for the nearest
sampled page (ordinal 263,743), 4.6 s for the median one and 5.6 s for the farthest, by the link model; the
gate holds only up to ordinal 208,000, the first fifth of the book. A remembered page also has to be resolved
against the whole listing (an ambiguous name, `RestoreOrDefaultReset`'s last frame), which is why
`remember::start` completes it. So the seek keeps waiting for the directory.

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
transfer); the sampled worst is 64 ms, for stored and deflated members alike. The table is the #34 run; with
the local header read in the first block, each member fetch here is one read shorter (730, 410, 250, 170
and 170 ms) and the acknowledgement columns are unchanged. Chunks of 64 and 128 KiB bring the
stored members' acknowledgement under 50 ms (43 and 45 ms sampled) and cost 770 and 450 ms instead of 210 ms for
a 1 MiB page. A deflated member read the decoder's 512 KiB input buffer, a constant, when this table was
measured; since #102 it reads the configured chunk like a stored one (pinned by
`a_remote_member_reads_its_local_header_with_its_first_block`, not re-measured here), so a 128 KiB policy
would hold for both methods.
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
| 2. p95 first preview ≤ 1.5 s | **First page: pass at every size**, 302 ms at 1M entries (312 ms on PLAN's fixture), in entry order and in the reader's file-name order. **Distant seek: pass** on PLAN's fixture (360 ms) and at 10k (409 ms) and 100k (882 ms) entries; **fails cold at 1M entries** (5.7 s, of which 2.95 s is the directory's transfer and 2.40 s its round trips), passes prefetched (172 ms). A cold distant seek, or a first page that must be the first by name, into a directory whose transfer alone passes 1.5 s needs a stated budget: proposed below. Simulated link. |
| 3. Cancel acknowledgement | At the reference share with 512 KiB reads, the approved budget is within one read and ≤ 65 ms for stored and deflated members (64 ms worst sampled). Kernel-blocked: not acknowledged; the mount is quarantined after the grace and the read is dropped on return. Captured separately above. |
| 4. `blocked_zip_mount_keeps_foreground_work_available_elsewhere` | **Pass.** |

### Proposed budget for directories larger than the gate (for sign-off on #102)

The first page of a book meets 1.5 s on the reference share whatever the directory's size. A cold distant
seek, and a first page that must be the book's first by name, wait for the whole directory, so on the
reference share they cost about

    3 + ⌈directory ÷ 1 MiB⌉ + ⌈(page + 1 KiB) ÷ 512 KiB⌉ round trips of 40 ms
    + (directory + page + 128 KiB) ÷ 20 MiB/s + listing CPU

which is 5.7 s (distant seek) and 5.9 s (first page by name) at a million entries. Each MiB of directory
adds about 91 ms (a 40 ms round trip and 51 ms of transfer), so the formula crosses 1.5 s near 12 MiB of
directory, about 200,000 short-named entries (100,000 measured at 882 ms). Proposal: keep PLAN §12's 1.5 s for
the first page at any size, and for a cold distant seek into a directory of up to 12 MiB; above that, budget a
cold distant seek by the formula (5.7 s at a million entries), and hold the prefetched seek (172 ms) to 1.5 s.
The roadmap moved from PLAN.md to issues, so the budget needs the maintainer's sign-off on #102; this report
does not approve it.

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
  share one serial bucket, so a read in flight is that execution's. Opening a book, finishing its listing and `page.validate()`'s `stat` calls read the
  mount outside the decode service; a mount that is dead then holds that call until it answers, and the window
  can still be closed or replaced. Pages of a folder on a mount decode in this process and have no read guard;
  archives read through their own workers and have none either. A loose image on a mount is not watched either. A reload that arrives before the stall limit
  (or after an open that failed) finds nothing quarantined to retry, so its page is refused with the notice once
  the stuck read is quarantined, and a second reload retries. The stall limit is a choice, not a measurement: a
  wanted page's read may wait 5 s before the mount is called blocked (a slow link must not read as a dead one),
  against the 250 ms grace after a cancel; both are `MountPolicy` fields, with the 50 ms poll. A region tile
  stuck on a mount is quarantined with its page, and is not announced until the reader turns to a page.
- **Repeats.** 12 distinct pages per fixture, not 50 cold repeats; 12 cold opens per first-page lane.
- **The local-disk lane after #102.** The local path still reads a member's header separately, so the table is
  the #34 run's; the #102 runs used tmpfs, where eviction cannot be requested.

## Follow-ups

Open work from this report is tracked in GitHub issues (reader mount quarantine landed in #98):

- Real SMB share and Windows UNC verification: #99.
- Cold 1M-entry remote ZIPs: the first page does not wait for the directory (302 ms); the budget for a cold
  distant seek into a larger directory awaits sign-off on #102.
