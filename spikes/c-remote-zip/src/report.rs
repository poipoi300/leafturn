//! The measurement tables, rendered as Markdown.

use crate::{
    blocked::{BlockedRun, Wait, blocked_mount},
    fixture::{Archive, ArchiveSpec, Target, build, distant_ordinals},
    measure::{
        Cancel, FIRST_PREVIEW_P95, FirstPage, Listing, Phase, Seek, cancel_during_member,
        direct_seek, distant_seek, distant_seek_chunked, first_page, percentile,
    },
};
use lt_format_host::book::PageOrdering;
use lt_provider_zip::REMOTE_READ;
use lt_source::LinkProfile;
use std::{
    fmt::Write as _,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

/// What to measure and where to put the generated archives.
#[derive(Clone, Debug)]
pub struct Config {
    /// A directory for archives, on the disk the cold lane should read from.
    pub scratch: PathBuf,
    /// Directory sizes of the PNG scaling rows.
    pub entries: Vec<usize>,
    /// Entries of PLAN §12's gate fixture (stored 1 MiB JPEG pages); zero skips it.
    pub gate_entries: usize,
    /// Bytes of each filler page of the gate fixture, which sets the archive's size.
    pub gate_filler: usize,
    /// Distant pages per directory size.
    pub samples: usize,
    /// Edge of the square noise page each sample fetches.
    pub edge: u32,
    /// How long a read may run before the watchdog calls its mount blocked.
    pub grace: Duration,
}

impl Config {
    /// Reads `--scratch DIR`, `--entries A,B`, `--gate-entries N`,
    /// `--gate-filler BYTES`, `--samples N`, `--edge PX` and `--grace-ms MS`
    /// from `args`, with PLAN §12's gate fixture as the default.
    ///
    /// # Errors
    ///
    /// The text of the first argument that is unknown or does not parse.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut config = Self {
            scratch: std::env::temp_dir(),
            entries: vec![10_000, 100_000],
            // 3,600 megabyte pages: a 3.5 GiB archive with a 220 KiB directory.
            gate_entries: 3600,
            gate_filler: 1 << 20,
            samples: 12,
            edge: 1024,
            grace: Duration::from_millis(250),
        };
        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            let value = args.next().ok_or(format!("{flag} needs a value"))?;
            let bad = |_| format!("{flag} {value}: not a number");
            match flag.as_str() {
                "--scratch" => config.scratch = PathBuf::from(&value),
                "--entries" => {
                    config.entries = value
                        .split(',')
                        .map(|part| part.parse().map_err(bad))
                        .collect::<Result<_, _>>()?;
                }
                "--gate-entries" => config.gate_entries = value.parse().map_err(bad)?,
                "--gate-filler" => config.gate_filler = value.parse().map_err(bad)?,
                "--samples" => config.samples = value.parse().map_err(bad)?,
                "--edge" => config.edge = value.parse().map_err(bad)?,
                "--grace-ms" => config.grace = Duration::from_millis(value.parse().map_err(bad)?),
                other => return Err(format!("unknown argument {other}")),
            }
        }
        if config.samples == 0 || config.edge == 0 {
            return Err("--samples and --edge must be at least 1".into());
        }
        if config.entries.iter().any(|&n| n < 2) || config.gate_entries == 1 {
            return Err(
                "every --entries value must be at least 2 and --gate-entries cannot be 1".into(),
            );
        }
        Ok(config)
    }
}

/// The distant seeks of one fixture.
#[derive(Clone, Debug)]
pub struct SeekRow {
    /// What the archive is.
    pub label: &'static str,
    /// The archive they ran against.
    pub archive: Archive,
    /// One seek per sampled page, cold.
    pub seeks: Vec<Seek>,
    /// Repeated cold opens to the first page, for each order and listing of [`FIRST_PAGE_LANES`].
    pub first_pages: Vec<(PageOrdering, Listing, Vec<FirstPage>)>,
}

impl SeekRow {
    /// Whether every seek stayed within the member, the directory and the slack.
    #[must_use]
    pub fn bytes_within_bound(&self) -> bool {
        self.seeks
            .iter()
            .all(|seek| seek.bytes() <= seek.byte_allowance(&self.archive))
    }

    /// The 95th-percentile link time of a cold seek: the modelled reads
    /// alone, which replay exactly.
    #[must_use]
    pub fn link_p95(&self) -> Duration {
        let times: Vec<_> = self.seeks.iter().map(Seek::link_time).collect();
        percentile(&times, 95)
    }

    /// The 95th-percentile time to the first preview, cold: link time plus
    /// the wall-clock work of opening, listing and decoding.
    #[must_use]
    pub fn cold_p95(&self) -> Duration {
        let times: Vec<_> = self.seeks.iter().map(Seek::first_preview).collect();
        percentile(&times, 95)
    }

    /// The same once the directory is already fetched: member and decode only.
    #[must_use]
    pub fn prefetched_p95(&self) -> Duration {
        let times: Vec<_> = self.seeks.iter().map(Seek::prefetched).collect();
        percentile(&times, 95)
    }
}

/// A fresh directory under the scratch location, removed when dropped, so a
/// run never touches a file it did not make.
fn workdir(config: &Config) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("remote-zip-")
        .tempdir_in(&config.scratch)
}

/// The first-page opens measured on every fixture: what the reader does in
/// entry and file-name order, and a file-name order that waits for every name.
pub const FIRST_PAGE_LANES: [(PageOrdering, Listing); 3] = [
    (PageOrdering::Entry, Listing::Prefix),
    (PageOrdering::FileName, Listing::Prefix),
    (PageOrdering::FileName, Listing::Complete),
];

/// The sampled distant pages and, first, page 0 at full size for the first-page lane.
fn targets(entries: usize, config: &Config) -> Vec<usize> {
    let mut targets = distant_ordinals(entries, config.samples, 7);
    targets.insert(0, 0);
    targets
}

/// The targets of `archive` past its first page.
fn distant(archive: &Archive) -> impl Iterator<Item = Target> + '_ {
    archive
        .targets
        .iter()
        .copied()
        .filter(|target| target.ordinal > 0)
}

fn png_archive(dir: &Path, config: &Config, entries: usize) -> io::Result<Archive> {
    build(
        &dir.join(format!("png-{entries}.zip")),
        &ArchiveSpec::png(entries, targets(entries, config), config.edge),
    )
}

fn gate_archive(dir: &Path, config: &Config) -> io::Result<Archive> {
    let targets = targets(config.gate_entries, config);
    let spec = ArchiveSpec {
        filler: config.gate_filler,
        ..ArchiveSpec::gate(config.gate_entries, targets)
    };
    build(&dir.join("gate.zip"), &spec)
}

fn run_seeks(
    label: &'static str,
    archive: Archive,
    profile: LinkProfile,
    runs: usize,
) -> Result<SeekRow, String> {
    let seeks = distant(&archive)
        .map(|target| distant_seek(&archive, profile, target).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let page = archive.targets[0];
    let first_pages = FIRST_PAGE_LANES
        .into_iter()
        .map(|(ordering, listing)| {
            let opens = (0..runs)
                .map(|_| {
                    first_page(&archive, profile, ordering, listing, page)
                        .map_err(|e| e.to_string())
                })
                .collect::<Result<_, _>>()?;
            Ok::<_, String>((ordering, listing, opens))
        })
        .collect::<Result<_, _>>()?;
    Ok(SeekRow {
        label,
        archive,
        seeks,
        first_pages,
    })
}

/// Runs the distant seeks of PLAN §12's gate fixture, then of every
/// configured PNG directory size, on `profile`.
///
/// # Errors
///
/// A fixture write or book failure.
pub fn seek_rows(config: &Config, profile: LinkProfile) -> Result<Vec<SeekRow>, String> {
    let dir = workdir(config).map_err(|error| error.to_string())?;
    let mut rows = Vec::new();
    if config.gate_entries > 0 {
        let archive = gate_archive(dir.path(), config).map_err(|error| error.to_string())?;
        rows.push(run_seeks(
            "PLAN §12: stored JPEG pages",
            archive,
            profile,
            config.samples,
        )?);
        let _ = std::fs::remove_file(&rows[0].archive.path);
    }
    for &entries in &config.entries {
        let archive = png_archive(dir.path(), config, entries).map_err(|e| e.to_string())?;
        rows.push(run_seeks(
            "scaling: stored PNG pages",
            archive,
            profile,
            config.samples,
        )?);
        let _ = std::fs::remove_file(&rows.last().expect("just pushed").archive.path);
    }
    Ok(rows)
}

fn ms(duration: Duration) -> String {
    format!("{:.0}", duration.as_secs_f64() * 1000.0)
}

fn ms1(duration: Duration) -> String {
    format!("{:.1}", duration.as_secs_f64() * 1000.0)
}

fn kib(bytes: u64) -> String {
    format!("{:.0}", bytes as f64 / 1024.0)
}

/// Renders the cold and prefetched distant-seek tables.
#[must_use]
pub fn render_seeks(rows: &[SeekRow], profile: LinkProfile) -> String {
    let mut out = format!(
        "Simulated link: {} ms round trip, {} MiB/s, reads of at most {} KiB; time is virtual, decode is wall-clock.\n\n",
        ms(profile.rtt),
        profile.bytes_per_second >> 20,
        profile.max_read >> 10,
    );
    out.push_str("| fixture | entries | directory KiB | member KiB | seeks | open + dir read KiB | member read KiB | total read KiB (max) | allowance KiB (min) | reads (open/dir/member) | directory reads (max) | preview edge px | cold p50 ms | cold p95 ms | prefetched p95 ms | bytes | cold p95 |\n");
    out.push_str(
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for row in rows {
        let representative = median_seek(&row.seeks);
        let cold: Vec<_> = row.seeks.iter().map(Seek::first_preview).collect();
        let max_bytes = row.seeks.iter().map(Seek::bytes).max().unwrap_or(0);
        let prefetch = row
            .seeks
            .iter()
            .map(|seek| seek.open.bytes + seek.directory.bytes)
            .max()
            .unwrap_or(0);
        let member = row
            .seeks
            .iter()
            .map(|seek| seek.member.bytes)
            .max()
            .unwrap_or(0);
        let allowance = row
            .seeks
            .iter()
            .map(|seek| seek.byte_allowance(&row.archive))
            .min()
            .unwrap_or(0);
        let most_reads = row
            .seeks
            .iter()
            .map(|seek| seek.directory.reads)
            .max()
            .unwrap_or(0);
        // A one-pixel filler decoded in place of the page would show here.
        let edges = row.seeks.iter().map(|seek| seek.preview_edge);
        let (low, high) = (edges.clone().min().unwrap_or(0), edges.max().unwrap_or(0));
        let preview = if low == high {
            low.to_string()
        } else {
            format!("{low}–{high}")
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {}/{}/{} | {} | {} | {} | {} | {} | {} | {} |",
            row.label,
            row.archive.directory.entry_count,
            kib(row.archive.directory.size),
            kib(representative.target.member_span),
            row.seeks.len(),
            kib(prefetch),
            kib(member),
            kib(max_bytes),
            kib(allowance),
            representative.open.reads,
            representative.directory.reads,
            representative.member.reads,
            most_reads,
            preview,
            ms(percentile(&cold, 50)),
            ms(row.cold_p95()),
            ms(row.prefetched_p95()),
            if row.bytes_within_bound() {
                "pass"
            } else {
                "FAIL"
            },
            if row.cold_p95() <= FIRST_PREVIEW_P95 {
                "pass"
            } else {
                "over 1.5 s"
            },
        );
    }
    out
}

/// The seek at the median time to first preview.
fn median_seek(seeks: &[Seek]) -> &Seek {
    let mut sorted: Vec<_> = seeks.iter().collect();
    sorted.sort_by_key(|seek| seek.first_preview());
    sorted[(sorted.len() - 1) / 2]
}

fn reads_time(phase: Phase, profile: LinkProfile) -> String {
    format!(
        "{} / {} / {}",
        phase.reads,
        ms(phase.round_trips(profile)),
        ms(phase.transfer(profile))
    )
}

/// Renders where the median cold distant seek of each fixture spent its time:
/// round trips and transfer for each phase on the link, then the wall-clock work.
#[must_use]
pub fn render_breakdown(rows: &[SeekRow], profile: LinkProfile) -> String {
    let mut out = String::from(
        "Median cold seek of each fixture. Link phases are `reads / round-trip ms / transfer ms`; CPU columns are wall-clock.\n\n\
         | fixture | entries | open | directory | member | round trips ms | transfer ms | open CPU ms | listing CPU ms | decode ms | total ms |\n\
         | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for row in rows {
        let seek = median_seek(&row.seeks);
        let phases = [seek.open, seek.directory, seek.member];
        let round_trips: Duration = phases.iter().map(|p| p.round_trips(profile)).sum();
        let transfer: Duration = phases.iter().map(|p| p.transfer(profile)).sum();
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            row.label,
            row.archive.directory.entry_count,
            reads_time(seek.open, profile),
            reads_time(seek.directory, profile),
            reads_time(seek.member, profile),
            ms(round_trips),
            ms(transfer),
            ms1(seek.open_wall),
            ms1(seek.listing_wall),
            ms1(seek.decode_wall),
            ms(seek.first_preview()),
        );
    }
    out
}

fn lane_label(ordering: PageOrdering, listing: Listing) -> String {
    let order = match ordering {
        PageOrdering::Entry => "entry",
        PageOrdering::FileName => "file name",
        PageOrdering::FileNameDescending => "file name, descending",
    };
    let wait = match listing {
        Listing::Prefix => "opening prefix",
        Listing::Complete => "whole directory",
    };
    format!("{order} ({wait})")
}

/// Renders the cold first-page opens of [`FIRST_PAGE_LANES`].
#[must_use]
pub fn render_first_pages(rows: &[SeekRow], profile: LinkProfile) -> String {
    let mut out = String::from(
        "| fixture | entries | order | opens | reads (open/dir/member) | read KiB | round trips ms | transfer ms | CPU ms (open/listing/decode, median) | cold p50 ms | cold p95 ms | same page once listed | cold p95 |\n\
         | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for row in rows {
        for (ordering, listing, opens) in &row.first_pages {
            let seeks: Vec<_> = opens.iter().map(|open| open.seek).collect();
            let seek = median_seek(&seeks);
            let phases = [seek.open, seek.directory, seek.member];
            let cold: Vec<_> = seeks.iter().map(Seek::first_preview).collect();
            let p95 = percentile(&cold, 95);
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | {}/{}/{} | {} | {} | {} | {} / {} / {} | {} | {} | {} | {} |",
                row.label,
                row.archive.directory.entry_count,
                lane_label(*ordering, *listing),
                opens.len(),
                seek.open.reads,
                seek.directory.reads,
                seek.member.reads,
                kib(seek.bytes()),
                ms(phases.iter().map(|p| p.round_trips(profile)).sum()),
                ms(phases.iter().map(|p| p.transfer(profile)).sum()),
                ms1(seek.open_wall),
                ms1(seek.listing_wall),
                ms1(seek.decode_wall),
                ms(percentile(&cold, 50)),
                ms(p95),
                if opens.iter().all(|open| open.settled) {
                    "yes"
                } else {
                    "NO"
                },
                if p95 <= FIRST_PREVIEW_P95 {
                    "pass"
                } else {
                    "over 1.5 s"
                },
            );
        }
    }
    out
}

/// One read size's cancellation behaviour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CancelRow {
    /// Whether the member is deflated rather than stored.
    pub deflated: bool,
    /// Bytes fetched per read, and between cancellation checks.
    pub read: usize,
    /// Link time to fetch the member without a cancel.
    pub member_time: Duration,
    /// Cancels raised.
    pub raised: usize,
    /// Median acknowledgement.
    pub median: Duration,
    /// Worst acknowledgement.
    pub worst: Duration,
}

/// Raises a cancel every few milliseconds through the fetch of one member,
/// for each chunk size, and records how long the decode takes to stop.
///
/// # Errors
///
/// A fixture or book failure.
pub fn cancel_rows(
    dir: &Path,
    profile: LinkProfile,
    reads: &[usize],
    edge: u32,
    deflate: bool,
) -> Result<Vec<CancelRow>, String> {
    let spec = ArchiveSpec {
        deflate,
        ..ArchiveSpec::png(1000, vec![900], edge)
    };
    let archive = build(&dir.join(format!("cancel-{deflate}.zip")), &spec)
        .map_err(|error| error.to_string())?;
    let target = archive.targets[0];
    let mut rows = Vec::new();
    for &read in reads {
        let member_time = distant_seek_chunked(&archive, profile, read, target)
            .map_err(|error| error.to_string())?
            .member
            .time;
        let mut acks = Vec::new();
        let mut after = Duration::from_millis(1);
        while after < member_time {
            match cancel_during_member(&archive, profile, read, target, after)
                .map_err(|error| error.to_string())?
            {
                Cancel::Acknowledged(ack) => acks.push(ack),
                Cancel::Completed => {}
            }
            after += Duration::from_millis(5);
        }
        rows.push(CancelRow {
            deflated: deflate,
            read,
            member_time,
            raised: acks.len(),
            median: percentile(&acks, 50),
            worst: percentile(&acks, 100),
        });
    }
    let _ = std::fs::remove_file(&archive.path);
    Ok(rows)
}

/// Renders the cancellation table.
#[must_use]
pub fn render_cancels(rows: &[CancelRow]) -> String {
    let mut out = String::from(
        "| members | chunk KiB | member fetch ms | cancels raised | ack median ms | ack worst ms |\n| --- | --- | --- | --- | --- | --- |\n",
    );
    for row in rows {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} |",
            if row.deflated { "deflated" } else { "stored" },
            row.read >> 10,
            ms(row.member_time),
            row.raised,
            ms(row.median),
            ms(row.worst),
        );
    }
    out
}

/// Runs the three kinds of wait with the page wanted and with it cancelled.
#[must_use]
pub fn blocked_runs(archive: &Archive, grace: Duration) -> Vec<BlockedRun> {
    let mut runs = vec![blocked_mount(archive, Wait::Held, grace, false)];
    for wait in [Wait::Hung, Wait::Kernel] {
        if wait == Wait::Kernel && !cfg!(unix) {
            continue;
        }
        for wanted in [true, false] {
            runs.push(blocked_mount(archive, wait, grace, wanted));
        }
    }
    runs
}

/// A yes/no for the questions that only a stuck mount raises; an
/// interruptible mount never gets stuck, so they do not apply to it.
fn only_if_stuck(run: &BlockedRun, flag: bool) -> &'static str {
    match (run.wait, flag) {
        (Wait::Held, _) => "-",
        (_, true) => "yes",
        (_, false) => "no",
    }
}

/// Renders the blocked-mount table.
#[must_use]
pub fn render_blocked(runs: &[BlockedRun]) -> String {
    let yes = |flag: bool| if flag { "yes" } else { "no" };
    let mut out = String::from(
        "| mount wait | page | decode stopped while blocked | quarantined after ms | subscribers failed | foreground decoded elsewhere | mount demand refused | stale publish | recoverable error | fresh decode after release |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for run in runs {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            run.wait.label(),
            if run.wanted { "wanted" } else { "cancelled" },
            yes(run.stopped_while_blocked),
            run.quarantine_after.map_or("-".into(), ms),
            run.subscribers_failed,
            only_if_stuck(run, run.foreground_elsewhere_ran),
            only_if_stuck(run, run.mount_demand_refused),
            yes(run.stale_publish),
            yes(run.recoverable_error),
            yes(run.recovered),
        );
    }
    out
}

/// The local-disk lane: the same seek straight from the file, cold when the OS allows.
///
/// # Errors
///
/// A fixture or book failure.
pub fn render_direct(config: &Config) -> Result<String, String> {
    let entries = config.entries.first().copied().unwrap_or(10_000);
    let dir = workdir(config).map_err(|error| error.to_string())?;
    let archive = png_archive(dir.path(), config, entries).map_err(|error| error.to_string())?;
    let mut times = Vec::new();
    let mut bytes = 0;
    let mut evicted = true;
    for target in distant(&archive) {
        let seek = direct_seek(&archive, target).map_err(|error| error.to_string())?;
        evicted &= seek.evicted;
        bytes = bytes.max(seek.bytes);
        times.push(seek.elapsed);
    }
    Ok(format!(
        "| entries | seeks | page cache before each seek | max bytes read KiB | p50 ms | p95 ms |\n| --- | --- | --- | --- | --- | --- |\n| {} | {} | {} | {} | {} | {} |\n",
        entries,
        times.len(),
        if evicted {
            "eviction requested (posix_fadvise DONTNEED; residency not verified)"
        } else {
            "not evicted (no eviction on this filesystem)"
        },
        kib(bytes),
        ms(percentile(&times, 50)),
        ms(percentile(&times, 95)),
    ))
}

/// Runs everything and renders the report body.
///
/// # Errors
///
/// A fixture, book or write failure.
pub fn run(config: &Config) -> Result<String, String> {
    let profile = LinkProfile::SHARE_40MS_20MIB;
    let rows = seek_rows(config, profile)?;
    let mut out = String::from("## Distant seek on the shaped share\n\n");
    out.push_str(&render_seeks(&rows, profile));
    out.push_str("\n## Where a cold distant seek's time goes\n\n");
    out.push_str(&render_breakdown(&rows, profile));
    out.push_str("\n## First page on the shaped share\n\n");
    out.push_str(&render_first_pages(&rows, profile));
    out.push_str("\n## Cancellation acknowledgement on a source that returns\n\n");
    let dir = workdir(config).map_err(|error| error.to_string())?;
    let chunks = [64 << 10, 128 << 10, 256 << 10, 512 << 10];
    let mut cancels = cancel_rows(dir.path(), profile, &chunks, config.edge, false)?;
    // Deflated members also follow the configured read size; sample one row
    // at the shipped remote read size.
    cancels.extend(cancel_rows(
        dir.path(),
        profile,
        &[REMOTE_READ],
        config.edge,
        true,
    )?);
    out.push_str(&render_cancels(&cancels));
    out.push_str("\n## Blocked mount\n\n");
    let archive = png_archive(
        dir.path(),
        &Config {
            samples: 1,
            ..config.clone()
        },
        1000,
    )
    .map_err(|error| error.to_string())?;
    out.push_str(&render_blocked(&blocked_runs(&archive, config.grace)));
    out.push_str("\n## Straight from the local disk\n\n");
    out.push_str(&render_direct(config)?);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &Path) -> Config {
        Config {
            scratch: dir.to_owned(),
            entries: vec![600],
            // The gate's directory and pages at their real size, with small
            // fillers so the archive is not gigabytes.
            gate_entries: 3600,
            gate_filler: 4096,
            samples: 3,
            edge: 128,
            grace: Duration::ZERO,
        }
    }

    #[test]
    fn arguments_override_the_gate_fixture() {
        fn args(parts: &[&str]) -> Vec<String> {
            parts.iter().map(ToString::to_string).collect()
        }
        let parsed = Config::parse(args(&[
            "--scratch",
            "/x",
            "--entries",
            "5,6",
            "--gate-entries",
            "7",
            "--gate-filler",
            "8",
            "--samples",
            "2",
            "--edge",
            "64",
            "--grace-ms",
            "9",
        ]))
        .unwrap();
        assert_eq!(parsed.scratch, PathBuf::from("/x"));
        assert_eq!(parsed.entries, [5, 6]);
        assert_eq!((parsed.gate_entries, parsed.gate_filler), (7, 8));
        assert_eq!((parsed.samples, parsed.edge), (2, 64));
        assert_eq!(parsed.grace, Duration::from_millis(9));
        let defaults = Config::parse(args(&[])).unwrap();
        assert_eq!(defaults.entries, [10_000, 100_000]);
        assert_eq!(
            (defaults.gate_entries, defaults.gate_filler),
            (3600, 1 << 20)
        );
        for bad in [["--bogus", "1"], ["--edge", "wide"]] {
            assert!(Config::parse(args(&bad)).is_err());
        }
        assert!(
            Config::parse(args(&["--edge"]))
                .unwrap_err()
                .contains("needs a value")
        );
        for zero in ["--samples", "--edge"] {
            let error = Config::parse(args(&[zero, "0"])).unwrap_err();
            assert!(error.contains("at least 1"), "{zero}: {error}");
        }
        for small in [
            ["--entries", "0"],
            ["--entries", "1"],
            ["--gate-entries", "1"],
        ] {
            let error = Config::parse(args(&small)).unwrap_err();
            assert!(error.contains("at least 2"), "{small:?}: {error}");
        }
        assert_eq!(distant_ordinals(2, 1, 7), [1]);
        assert!(
            distant_ordinals(3, 1, 7)
                .into_iter()
                .all(|ordinal| ordinal > 0)
        );
    }

    #[test]
    fn the_specified_fixture_holds_the_distant_seek_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let profile = LinkProfile::SHARE_40MS_20MIB;
        let rows = seek_rows(&config(dir.path()), profile).unwrap();
        let table = render_seeks(&rows, profile);
        let gate = &rows[0];
        assert_eq!(gate.label, "PLAN §12: stored JPEG pages");
        assert!(
            gate.archive.directory.size < 256 << 10,
            "index under 256 KiB"
        );
        assert!(gate.bytes_within_bound(), "{table}");
        // The deterministic half of the gate: the modelled reads alone. The
        // wall-clock work is in the table, but it depends on the host's load.
        assert!(gate.link_p95() <= FIRST_PREVIEW_P95, "{table}");
        let prefetched: Vec<_> = gate.seeks.iter().map(|seek| seek.member.time).collect();
        assert!(percentile(&prefetched, 95) < gate.link_p95());
        // Every byte is read once: the 64 KiB head the registry probes, the end
        // record, the directory and the member. A JPEG's metadata credit
        // always forces the reader to resubmit the job; the refused member is
        // held for it, so the member is not fetched again.
        for seek in &gate.seeks {
            let needed = 65_536 + 65_557 + gate.archive.directory.size + seek.target.member_span;
            assert!(seek.bytes() <= needed, "{} > {needed}", seek.bytes());
        }
        assert_eq!(rows.len(), 2, "the PNG scaling row follows the gate row");
        assert!(rows[1].bytes_within_bound(), "{table}");
        assert!(rows[1].link_p95() <= FIRST_PREVIEW_P95, "{table}");

        // A scaling directory larger than SMALL_DIRECTORY_BYTES also stays well within 1.5 s cold.
        let large_rows = seek_rows(
            &Config {
                entries: vec![10_000],
                gate_entries: 0,
                ..config(dir.path())
            },
            profile,
        )
        .unwrap();
        assert!(large_rows[0].bytes_within_bound());
        assert!(large_rows[0].link_p95() <= FIRST_PREVIEW_P95);
        assert!(
            large_rows[0]
                .seeks
                .iter()
                .all(|seek| seek.directory.reads <= 1)
        );
        // Page 0 is the first-page lanes' and not a distant seek.
        assert!(rows.iter().all(|row| row.seeks.len() == 3));
        assert!(gate.seeks.iter().all(|seek| seek.target.ordinal > 0));
        for row in &rows {
            assert_eq!(row.first_pages.len(), FIRST_PAGE_LANES.len());
            for (ordering, listing, opens) in &row.first_pages {
                assert_eq!(opens.len(), 3);
                for open in opens {
                    assert!(open.settled, "{ordering:?} {listing:?}");
                    assert_eq!(open.seek.target.ordinal, 0);
                    assert!(open.seek.link_time() <= FIRST_PREVIEW_P95);
                    if *listing == Listing::Prefix {
                        assert_eq!(open.seek.directory.reads, 0);
                    }
                }
            }
        }
        let breakdown = render_breakdown(&rows, profile);
        assert!(
            breakdown.contains("| PLAN §12: stored JPEG pages | 3600 | 3 / 120 / "),
            "{breakdown}"
        );
        let first = render_first_pages(&rows, profile);
        for lane in [
            "| entry (opening prefix) | 3 | 3/0/",
            "| file name (opening prefix) | 3 |",
            "| file name (whole directory) | 3 |",
        ] {
            assert!(first.contains(lane), "{lane}\n{first}");
        }
        assert!(
            !first.contains("| NO |") && !first.contains("over 1.5 s"),
            "{first}"
        );
    }

    #[test]
    fn a_slow_or_unsettled_first_page_is_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let archive = png_archive(dir.path(), &config(dir.path()), 600).unwrap();
        let profile = LinkProfile::SHARE_40MS_20MIB;
        let slow = Phase {
            bytes: 1 << 20,
            reads: 60,
            time: Duration::from_secs(6),
        };
        let seek = Seek {
            target: archive.targets[0],
            open: Phase::default(),
            directory: slow,
            member: Phase::default(),
            open_wall: Duration::ZERO,
            listing_wall: Duration::from_millis(1),
            decode_wall: Duration::ZERO,
            preview_edge: 1,
        };
        let row = SeekRow {
            label: "synthetic",
            archive,
            seeks: vec![seek],
            first_pages: vec![(
                PageOrdering::FileNameDescending,
                Listing::Complete,
                vec![FirstPage {
                    seek,
                    settled: false,
                }],
            )],
        };
        let table = render_first_pages(std::slice::from_ref(&row), profile);
        assert!(
            table.contains("| file name, descending (whole directory) | 1 | 0/60/0 |"),
            "{table}"
        );
        assert!(
            table.contains("| 2400 | 3600 | 0.0 / 1.0 / 0.0 | 6001 | 6001 | NO | over 1.5 s |"),
            "{table}"
        );
        let seeks_table = render_seeks(
            &[SeekRow {
                label: "range",
                archive: row.archive.clone(),
                seeks: vec![
                    Seek {
                        preview_edge: 512,
                        ..seek
                    },
                    Seek {
                        preview_edge: 1024,
                        ..seek
                    },
                ],
                first_pages: Vec::new(),
            }],
            profile,
        );
        assert!(seeks_table.contains("| 512–1024 |"), "{seeks_table}");
        let breakdown = render_breakdown(&[row], profile);
        assert!(breakdown.contains("| 60 / 2400 / 3600 |"), "{breakdown}");
    }

    #[test]
    fn smaller_reads_acknowledge_a_cancel_sooner_for_stored_and_deflated_members() {
        let dir = tempfile::tempdir().unwrap();
        let profile = LinkProfile::SHARE_40MS_20MIB;
        let rows = cancel_rows(dir.path(), profile, &[64 << 10, 512 << 10], 512, false).unwrap();
        assert!(rows[0].worst < rows[1].worst, "{rows:?}");
        assert!(
            rows[0].member_time > rows[1].member_time,
            "smaller reads cost more round trips"
        );
        for row in &rows {
            assert!(row.raised > 0 && !row.deflated);
            assert!(row.worst <= profile.read_cost(row.read), "{row:?}");
        }
        // A deflated member takes several input reads to fill one output
        // chunk; a cancel must still stop it within one read. The fetch is
        // 1 MiB, so it spans more than one 512 KiB read.
        let deflated = cancel_rows(dir.path(), profile, &[REMOTE_READ], 1024, true).unwrap();
        let row = deflated[0];
        assert!(row.deflated && row.raised > 0);
        assert!(row.member_time > profile.read_cost(REMOTE_READ), "{row:?}");
        assert!(row.worst <= profile.read_cost(REMOTE_READ), "{row:?}");
        let table = render_cancels(&deflated);
        assert!(table.contains("| deflated | 512 |"), "{table}");
    }

    #[test]
    fn the_blocked_table_covers_every_wait() {
        let dir = tempfile::tempdir().unwrap();
        let archive = png_archive(dir.path(), &config(dir.path()), 600).unwrap();
        let runs = blocked_runs(&archive, Duration::ZERO);
        assert_eq!(runs.len(), if cfg!(unix) { 5 } else { 3 });
        let table = render_blocked(&runs);
        assert!(table.contains("kernel-blocked") || !cfg!(unix));
        assert!(table.contains("uninterruptible (gate) | wanted"));
        assert!(
            table.contains("| interruptible | cancelled | yes | - | 0 | - | - | no |"),
            "{table}"
        );
    }

    #[test]
    fn the_direct_lane_does_not_claim_an_eviction_it_cannot_make() {
        let dir = tempfile::tempdir().unwrap();
        let table = render_direct(&config(dir.path())).unwrap();
        assert!(table.contains("| 600 | 3 |"), "{table}");
        assert!(
            table.contains("eviction requested") || table.contains("not evicted"),
            "{table}"
        );
    }

    #[test]
    fn a_run_leaves_the_scratch_directory_as_it_found_it() {
        let dir = tempfile::tempdir().unwrap();
        // A file whose name a run might once have reused is left alone.
        let sentinel = dir.path().join("remote-zip-600.zip");
        std::fs::write(&sentinel, b"keep me").unwrap();
        run(&config(dir.path())).unwrap();
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"keep me");
        let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "only the sentinel remains");
    }

    #[test]
    fn the_full_report_has_every_section() {
        let dir = tempfile::tempdir().unwrap();
        let report = run(&config(dir.path())).unwrap();
        for heading in [
            "## Distant seek on the shaped share",
            "## Where a cold distant seek's time goes",
            "## First page on the shaped share",
            "## Cancellation acknowledgement",
            "## Blocked mount",
            "## Straight from the local disk",
        ] {
            assert!(report.contains(heading), "{heading}");
        }
    }
}
