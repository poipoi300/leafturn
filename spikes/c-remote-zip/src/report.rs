//! The measurement tables, rendered as Markdown.

use crate::{
    blocked::{BlockedRun, Wait, blocked_mount},
    fixture::{Archive, ArchiveSpec, build, distant_ordinals},
    measure::{
        Cancel, FIRST_PREVIEW_P95, Seek, cancel_during_member, direct_seek, distant_seek,
        distant_seek_chunked, percentile,
    },
};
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
    /// Directory sizes to measure.
    pub entries: Vec<usize>,
    /// Distant pages per directory size.
    pub samples: usize,
    /// Edge of the square noise page each sample fetches.
    pub edge: u32,
    /// How long a read may run before the watchdog calls its mount blocked.
    pub grace: Duration,
}

impl Config {
    /// Reads `--scratch DIR`, `--entries A,B`, `--samples N`, `--edge PX` and
    /// `--grace-ms MS` from `args`, with the gate fixture as the default.
    ///
    /// # Errors
    ///
    /// The text of the first argument that is unknown or does not parse.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut config = Self {
            scratch: std::env::temp_dir(),
            entries: vec![10_000, 100_000],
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
                "--samples" => config.samples = value.parse().map_err(bad)?,
                "--edge" => config.edge = value.parse().map_err(bad)?,
                "--grace-ms" => config.grace = Duration::from_millis(value.parse().map_err(bad)?),
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(config)
    }
}

/// The distant seeks of one directory size.
#[derive(Clone, Debug)]
pub struct SeekRow {
    /// The archive they ran against.
    pub archive: Archive,
    /// One seek per sampled page, cold.
    pub seeks: Vec<Seek>,
}

impl SeekRow {
    /// Whether every seek stayed within the member, the directory and the slack.
    #[must_use]
    pub fn bytes_within_bound(&self) -> bool {
        self.seeks
            .iter()
            .all(|seek| seek.bytes() <= seek.byte_allowance(&self.archive))
    }

    /// The 95th-percentile time to the first preview, cold.
    #[must_use]
    pub fn cold_p95(&self) -> Duration {
        let times: Vec<_> = self.seeks.iter().map(Seek::first_preview).collect();
        percentile(&times, 95)
    }

    /// The same once the directory is already fetched: member and decode only.
    #[must_use]
    pub fn prefetched_p95(&self) -> Duration {
        let times: Vec<_> = self
            .seeks
            .iter()
            .map(|seek| seek.member.time + seek.decode_cpu)
            .collect();
        percentile(&times, 95)
    }
}

fn archive_for(config: &Config, entries: usize) -> io::Result<Archive> {
    let spec = ArchiveSpec {
        entries,
        targets: distant_ordinals(entries, config.samples, 7),
        edge: config.edge,
    };
    build(
        &config.scratch.join(format!("remote-zip-{entries}.zip")),
        &spec,
    )
}

/// Runs the distant seeks of every configured directory size on `profile`.
///
/// # Errors
///
/// A fixture write or book failure.
pub fn seek_rows(config: &Config, profile: LinkProfile) -> Result<Vec<SeekRow>, String> {
    let mut rows = Vec::new();
    for &entries in &config.entries {
        let archive = archive_for(config, entries).map_err(|error| error.to_string())?;
        let seeks = archive
            .targets
            .iter()
            .map(|&target| distant_seek(&archive, profile, target).map_err(|e| e.to_string()))
            .collect::<Result<_, _>>()?;
        let _ = std::fs::remove_file(&archive.path);
        rows.push(SeekRow { archive, seeks });
    }
    Ok(rows)
}

fn ms(duration: Duration) -> String {
    format!("{:.0}", duration.as_secs_f64() * 1000.0)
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
    out.push_str("| entries | directory KiB | member KiB | seeks | directory prefetch read KiB | member read KiB | total read KiB (max) | allowance KiB (min) | reads (open/dir/member) | cold p50 ms | cold p95 ms | prefetched p95 ms | bytes | cold p95 |\n");
    out.push_str(
        "| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for row in rows {
        let first = &row.seeks[0];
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
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {}/{}/{} | {} | {} | {} | {} | {} |",
            row.archive.directory.entry_count,
            kib(row.archive.directory.size),
            kib(first.target.member_span),
            row.seeks.len(),
            kib(prefetch),
            kib(member),
            kib(max_bytes),
            kib(allowance),
            first.open.reads,
            first.directory.reads,
            first.member.reads,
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

/// One read size's cancellation behaviour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CancelRow {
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
    scratch: &Path,
    profile: LinkProfile,
    reads: &[usize],
    edge: u32,
) -> Result<Vec<CancelRow>, String> {
    let spec = ArchiveSpec {
        entries: 1000,
        targets: vec![900],
        edge,
    };
    let archive =
        build(&scratch.join("remote-zip-cancel.zip"), &spec).map_err(|error| error.to_string())?;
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
        "| chunk KiB | member fetch ms | cancels raised | ack median ms | ack worst ms |\n| --- | --- | --- | --- | --- |\n",
    );
    for row in rows {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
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
        "| mount wait | page | decode stopped while blocked | quarantined after ms | subscribers failed | foreground elsewhere ran | mount demand refused | stale publish | recoverable error | recovered |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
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
    let archive = archive_for(config, entries).map_err(|error| error.to_string())?;
    let mut times = Vec::new();
    let mut bytes = 0;
    let mut cold = false;
    for &target in &archive.targets {
        let seek = direct_seek(&archive, target).map_err(|error| error.to_string())?;
        cold |= seek.evicted;
        bytes = bytes.max(seek.bytes);
        times.push(seek.elapsed);
    }
    let _ = std::fs::remove_file(&archive.path);
    Ok(format!(
        "| entries | seeks | page cache before each seek | max bytes read KiB | p50 ms | p95 ms |\n| --- | --- | --- | --- | --- | --- |\n| {} | {} | {} | {} | {} | {} |\n",
        entries,
        times.len(),
        if cold {
            "evicted (posix_fadvise DONTNEED)"
        } else {
            "not evicted"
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
    let mut out = String::from("## Distant seek on the shaped share\n\n");
    out.push_str(&render_seeks(&seek_rows(config, profile)?, profile));
    out.push_str("\n## Cancellation acknowledgement on a source that returns\n\n");
    let cancels = cancel_rows(
        &config.scratch,
        profile,
        &[64 << 10, 128 << 10, 256 << 10, 512 << 10],
        config.edge,
    )?;
    out.push_str(&render_cancels(&cancels));
    out.push_str("\n## Blocked mount\n\n");
    let archive = archive_for(
        &Config {
            samples: 1,
            ..config.clone()
        },
        1000,
    )
    .map_err(|error| error.to_string())?;
    out.push_str(&render_blocked(&blocked_runs(&archive, config.grace)));
    let _ = std::fs::remove_file(&archive.path);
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
        assert_eq!((parsed.samples, parsed.edge), (2, 64));
        assert_eq!(parsed.grace, Duration::from_millis(9));
        assert_eq!(Config::parse(args(&[])).unwrap().entries, [10_000, 100_000]);
        assert!(
            Config::parse(args(&["--bogus", "1"]))
                .unwrap_err()
                .contains("--bogus")
        );
        assert!(
            Config::parse(args(&["--edge"]))
                .unwrap_err()
                .contains("needs a value")
        );
        assert!(
            Config::parse(args(&["--edge", "wide"]))
                .unwrap_err()
                .contains("not a number")
        );
    }

    #[test]
    fn the_gate_fixture_holds_the_distant_seek_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            entries: vec![10_000],
            edge: 1024,
            ..config(dir.path())
        };
        let profile = LinkProfile::SHARE_40MS_20MIB;
        let rows = seek_rows(&config, profile).unwrap();
        let row = &rows[0];
        assert!(row.bytes_within_bound(), "{}", render_seeks(&rows, profile));
        assert!(
            row.cold_p95() <= FIRST_PREVIEW_P95,
            "{}",
            render_seeks(&rows, profile)
        );
        assert!(row.prefetched_p95() < row.cold_p95());
        let table = render_seeks(&rows, profile);
        assert!(table.contains("| pass | pass |"), "{table}");
    }

    #[test]
    fn smaller_reads_acknowledge_a_cancel_sooner() {
        let dir = tempfile::tempdir().unwrap();
        let profile = LinkProfile::SHARE_40MS_20MIB;
        let rows = cancel_rows(dir.path(), profile, &[64 << 10, 512 << 10], 512).unwrap();
        assert!(rows[0].worst < rows[1].worst);
        for row in &rows {
            assert!(row.raised > 0);
            assert!(row.worst <= profile.read_cost(row.read), "{row:?}");
        }
        assert!(
            rows[0].member_time > rows[1].member_time,
            "smaller reads cost more round trips"
        );
        let table = render_cancels(&rows);
        assert!(table.contains("| 64 |") && table.contains("| 512 |"));
    }

    #[test]
    fn the_blocked_table_covers_every_wait() {
        let dir = tempfile::tempdir().unwrap();
        let archive = archive_for(&config(dir.path()), 600).unwrap();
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
    fn the_direct_lane_reads_the_same_bytes_as_the_member_and_directory_need() {
        let dir = tempfile::tempdir().unwrap();
        let table = render_direct(&config(dir.path())).unwrap();
        assert!(table.contains("| 600 | 3 |"), "{table}");
    }

    #[test]
    fn the_full_report_has_every_section() {
        let dir = tempfile::tempdir().unwrap();
        let report = run(&config(dir.path())).unwrap();
        for heading in [
            "## Distant seek on the shaped share",
            "## Cancellation acknowledgement",
            "## Blocked mount",
            "## Straight from the local disk",
        ] {
            assert!(report.contains(heading), "{heading}");
        }
    }
}
