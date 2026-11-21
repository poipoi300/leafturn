# Spike C follow-up · Distant seeks on remote ZIP books

[Spike C](c-archives.md) bounded bytes on distant seeks and cancelled promptly returning reads. It did not
measure a 40 ms round trip or a read that never returns. This report does both through the product ZIP path
(`lt-format-host` book → `lt-provider-zip` → a `ByteSource`), and records what the measurements forced into
the product. Issue [#34](https://github.com/poipoi300/leafturn/issues/34).

## What is simulated and what is real

| Lane | Medium | Real or simulated |
| --- | --- | --- |
| Shaped share | `lt_source::ShapedSource` over a local file, billed to a `Link` | **Simulated.** Each read costs one 40 ms round trip plus `bytes / 20 MiB/s` on a virtual clock. No jitter, reads of at most 1 MiB, one read in flight (pessimistic for a real share, where round trips overlap). Link time is exact and replays identically; **decode time is wall-clock**. |
| Local disk | the file itself, page cache for the file dropped with `posix_fadvise(DONTNEED)` before each seek | **Real.** NVMe behind ntfs3 (`/mnt/windows`). `drop_caches` needs root and was not used, so this is the file's pages only. |
| Interruptible mount | a gate the harness holds shut; a waiting read returns when the harness interrupts it | Simulated. |
| Uninterruptible mount | the same gate, ignoring the interrupt | Simulated. |
| Kernel-blocked mount | `read(2)` on a `UnixStream` whose peer says nothing | **Real kernel block.** The thread sits in the syscall; no flag wakes it. Ended by shutting the peer down. |
| SMB share, Windows, macOS | — | **Not run.** See [Not measured](#not-measured). |

The fixture is a generated ZIP of one-pixel PNG pages with twelve full-size noise PNGs (stored, so about one
byte per pixel) at seeded ordinals in the back three quarters of the archive. A seek is a cold
`Book::open_zip`, `finish_listing` and a preview decode of one of those pages. Nothing is committed: the
harness builds the archive in a scratch directory and removes it.

Reproduce: `cargo run --release -p lt-spike-c-remote-zip --bin remote-zip -- --scratch <dir on the disk under test> --entries 10000,100000,1000000 --samples 12 --edge 1024 --grace-ms 250`.
`cargo nextest run -p lt-spike-c-remote-zip` asserts the 10,000-entry gate row, the cancel bound and every
blocked-mount outcome with the model's virtual time and a zero grace.

## Setup

AMD Ryzen 9 9950X3D (32 threads), Linux 7.3 (zen), release build, one machine, 1-minute load average 22–27
during the runs (decode milliseconds are noisy; link milliseconds are not). Not a PLAN §12 reference machine.

## Pass criteria (from the issue and PLAN §12)

1. Total bytes read ≤ member + directory + 512 KiB, for a distant seek on the share profile.
2. p95 first preview ≤ 1.5 s on the same profile.
3. Cancellation acknowledgement, on a source that returns, captured separately from the kernel-blocked case.
4. `lt-sched::blocked_zip_mount_keeps_foreground_work_available_elsewhere`: bounded permits, prompt cancel on
   an interruptible source, no stale publish and no unlimited retries on an uninterruptible one.

## Before: what the shipped reader did on the share

Measured at the parent commit's read path (64 KiB directory windows, 64 KiB member chunks), 40 ms / 20 MiB/s.
Every seek in a row was identical, so one is shown.

| Fixture | Reads (open/dir/member) | Link time (open / dir / member) | Total | Gate |
| --- | --- | --- | --- | --- |
| 1,000 entries, 2 MiB page | 4 / 2 / 34 | 172 / 86 / 1,460 ms | 1,718 ms | over 1.5 s |
| 10,000 entries, 1 MiB page | 4 / 11 / 18 | 172 / 472 / 770 ms | 1,415 ms | passes by 85 ms |
| 100,000 entries, 2 MiB page | 6 / 98 / 34 | 252 / 4,218 / 1,460 ms | 5,931 ms | over 1.5 s |

Bytes were already inside the allowance. Time was not: every 64 KiB read costs a full round trip, so a 2 MiB
member is 34 round trips and a 6 MiB directory 98.

## What changed

- **Windows grow on a sequential source.** `EntryIter` reads the directory 64 KiB, then 256 KiB, then 1 MiB at
  a time. The first window stays small so a book that wants only its first rows does not wait for a megabyte.
  A window never passes the directory's end.
- **Members are read 512 KiB at a time** (`lt_provider_zip::REMOTE_READ`), for stored members through the host's
  chunk loop and for deflated ones through the decoder's input buffer. A window never passes the member.
- **A ZIP on a network mount takes the mount's single read slot** (`PageDecode::serial`), so a seek and the
  speculative pages behind it never run two distant reads at once. `lt_source::FileSource::seek_class` reports
  `Sequential` for NFS, SMB, SMB2, CIFS, Ceph, AFS, 9P and FUSE (Linux `fstatfs`), for a UNC or remote drive
  path (Windows) and for a mount without `MNT_LOCAL` (macOS). Windows and macOS compile; only Linux ran.
- **The scheduler can quarantine a mount** (`Scheduler::quarantine`, `retry_device`, `reject_quarantined`):
  below.

The 512 KiB choice is the sweep below: a smaller chunk acknowledges a cancel sooner and costs round trips.

## Results

Simulated link: 40 ms round trip, 20 MiB/s, reads of at most 1024 KiB; time is virtual, decode is wall-clock.

| entries | directory KiB | member KiB | seeks | directory prefetch read KiB | member read KiB | total read KiB (max) | allowance KiB (min) | reads (open/dir/member) | cold p50 ms | cold p95 ms | prefetched p95 ms | bytes | cold p95 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 10000 | 605 | 1025 | 12 | 926 | 1025 | 1951 | 2143 | 4/4/4 | 577 | 578 | 213 | pass | pass |
| 100000 | 6055 | 1025 | 12 | 6375 | 1025 | 7400 | 7592 | 6/11/4 | 1203 | 1204 | 212 | pass | pass |
| 1000000 | 60547 | 1025 | 12 | 60867 | 1025 | 61892 | 62084 | 6/64/4 | 5985 | 5985 | 213 | pass | over 1.5 s |

Bytes: every seek stays inside the allowance. The reader spends about 320 KiB more than the member and the
directory need (the end record is read twice, once to open and once to finish the listing, and the first
directory window is read twice). That leaves 192 KiB of the 512 KiB slack at every size. It is a follow-up to
read each only once, not a reason to widen the slack.

Time: the 10,000-entry fixture the gate describes passes at 578 ms. The 100,000-entry directory (6 MiB) passes
at 1.2–1.3 s. A **cold** distant seek into a 1,000,000-entry archive (60 MiB of directory) takes 6.0 s: the
directory alone is 3.0 s of transfer at 20 MiB/s plus 64 round trips, so no read policy meets 1.5 s without
the directory already fetched. The *prefetched* column is the seek once the directory is in (member and decode
only): 212–213 ms for a 1 MiB page, 346 ms for 2 MiB. The reader already lists the directory in the background
(`finish_listing`); keeping that prefetch ahead of a jump is what holds the gate at a million entries, and it
is measured here only as the prefetched lane.

### Cancellation on a source that returns

| chunk KiB | member fetch ms | cancels raised | ack median ms | ack worst ms |
| --- | --- | --- | --- | --- |
| 64 | 770 | 154 | 22 | 43 |
| 128 | 450 | 90 | 23 | 45 |
| 256 | 290 | 58 | 24 | 52 |
| 512 | 210 | 42 | 29 | 64 |

A read in flight cannot be interrupted, so a cancel is acknowledged when the current read returns: at most
`round trip + chunk / bandwidth`. At the shipped 512 KiB chunk the worst acknowledgement is 64 ms; a 64 KiB chunk
brings it to 43 ms and costs 770 ms instead of 210 ms for a 1 MiB page. PLAN §12's "cancel acknowledged ≤ 50 ms"
is a solid-group row; **it cannot hold for a read in flight on a 40 ms-RTT share** (the round trip alone is 40 ms).
Proposal, for sign-off (PLAN is unchanged): restate the remote ZIP row as "acknowledged within one read, ≤ 65 ms
at the reference share".

### A blocked mount

| mount wait | page | decode stopped while blocked | quarantined after ms | subscribers failed | foreground elsewhere ran | mount demand refused | stale publish | recoverable error | recovered |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| interruptible | cancelled | yes | - | 0 | - | - | no | no | yes |
| uninterruptible (gate) | wanted | no | 250 | 1 | yes | yes | no | yes | yes |
| uninterruptible (gate) | cancelled | no | 250 | 0 | yes | yes | no | no | yes |
| kernel-blocked (socket read) | wanted | no | 250 | 1 | yes | yes | no | yes | yes |
| kernel-blocked (socket read) | cancelled | no | 250 | 0 | yes | yes | no | no | yes |

`quarantined after` is real time from the reader moving on (cancelled) or from the start of the read (wanted)
to the watchdog's decision, with a 250 ms grace; it is the grace, since the harness checks the read watch
continuously. The stuck decode never stops by itself: the interruptible mount is the only one whose read
returns at the cancel. In the other four rows the scheduler frees the stuck worker's CPU and read slots,
keeps its byte credit (the kernel may still write into its buffers), fails the demand with a recoverable
error where the page was still wanted, refuses new demand for the mount immediately, and drops the late
result when the read finally returns. `lt-sched::blocked_zip_mount_keeps_foreground_work_available_elsewhere`
adds the bounds the end-to-end run does not repeat: two workers and two stuck mounts still leave a third mount
and the local disk running; a retry runs one replacement, which, if also stuck, closes the mount after two
stuck workers (`MAX_BLOCKED_PER_DEVICE`), never a third execution; four stuck workers anywhere
(`MAX_BLOCKED_TOTAL`) refuse every retry; and a replacement's pixels survive the stuck read's late result.

### Straight from the local disk

| entries | seeks | page cache before each seek | max bytes read KiB | p50 ms | p95 ms |
| --- | --- | --- | --- | --- | --- |
| 10000 | 12 | evicted (posix_fadvise DONTNEED) | 1951 | 8 | 12 |

The same seek reads the same 1,951 KiB with the file's cache dropped and returns in single-digit
milliseconds. Cold NVMe is not the constraint; the share profile is.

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
the Windows captures of #19.

## Decision

| Criterion | Result |
| --- | --- |
| 1. Bytes ≤ member + directory + 512 KiB | **Pass** at 10k, 100k and 1M entries; 192 KiB headroom. |
| 2. p95 first preview ≤ 1.5 s | **Pass** at 10k (578 ms) and 100k (1.2–1.3 s) entries. **Fails cold at 1M** (5,985 ms); passes prefetched (213 ms). Simulated link, wall-clock decode. |
| 3. Cancel acknowledgement | Source that returns: ≤ 64 ms (one read). Kernel-blocked: not acknowledged; the mount is quarantined after the grace and the read is dropped on return. Captured separately above. |
| 4. `blocked_zip_mount_keeps_foreground_work_available_elsewhere` | **Pass.** |

## Not measured

- **SMB and real latency.** No share was available and the rules forbid a real network service. The share is the
  simulated link above. A run on a real SMB mount, on Windows and Linux (cifs), is open.
- **Windows and macOS.** `FileSource::seek_class` for UNC paths, remote drive letters and `MNT_LOCAL`
  compiles on both targets and never ran; the kernel-blocked lane is Unix only (the socket pair).
- **OS-cold NVMe** beyond the file's own pages (`drop_caches` was not available).
- **NeeView on a share:** needs the Windows captures of #19 (and the replay of #80).
- **Wiring the quarantine into the reader.** `lt-ui`'s decode loop does not yet watch for a stuck read, call
  `quarantine`, or fail the returned subscribers; that file is being changed by #33. The pieces it needs are
  here: `ReadWatch`/`WatchedSource` in `lt-source`, `Scheduler::quarantine` in `lt-sched`, and
  `BookError::is_mount_blocked`.

## Follow-ups

| Owner | Item | Closes when |
| --- | --- | --- |
| `lt-ui` after #33 | Watch each serial worker's `ReadWatch`, quarantine a stuck mount, fail its subscribers with a "retry / open elsewhere" notice, reopen the source for a retry | the scenario in `blocked.rs` passes through the reader's own loop |
| Windows | Run this report against an SMB share and a UNC path; verify `seek_class` and the Windows quarantine behaviour | the shaped and real SMB rows agree or the model is corrected |
| `lt-provider-zip` | Read the end record and the first directory window once per open (about 320 KiB saved) | the headroom column grows by that much |
| Reader | Keep directory prefetch ahead of a jump for million-entry archives | the cold 1M row meets 1.5 s whenever the book has been open for 3 s |
