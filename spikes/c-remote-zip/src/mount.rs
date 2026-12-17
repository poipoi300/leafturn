//! Native mount measurement mode: generates synthetic archives on local scratch
//! (`--source`), reads them through an existing read-only share mapping (`--mount`),
//! verifies pixel-exact content and `SeekClass` / `PageDecode::serial`, and compares
//! client-cold, eviction-requested, warm-reread, and uninstrumented runs against the
//! modeled [`lt_source::Link`].

use crate::{
    fixture::{Archive, ArchiveSpec, Target, build, distant_ordinals, distant_range},
    measure::{
        FIRST_PREVIEW_P95, SLACK_BYTES, Seek, decode_as_the_reader, distant_seek, evict_cache,
        percentile, stills,
    },
};
use lt_format_api::ProviderError;
use lt_format_host::{
    book::{Book, BookError, DecodedPage, ZipOptions},
    source::Medium,
};
use lt_source::{ByteSource, FileSource, LinkProfile, SeekClass};
use std::{
    fmt::Write as _,
    fs::OpenOptions,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Largest archive size in MiB allowed for synthetic fixtures written to `--source`.
const MAX_ARCHIVE_MIB: u64 = 250;
const BYTES_PER_MIB: u64 = 1 << 20;

/// Default wall-clock delay before raising an in-flight cancel on the mount.
pub const DEFAULT_CANCEL_AFTER_MS: u64 = 15;

/// Configuration for the native mount check (`remote-zip mount ...`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountConfig {
    /// Local writable scratch directory mapped to the share.
    pub source: PathBuf,
    /// Existing read-only share mount / UNC / mapped-drive path for `source`.
    pub mount: PathBuf,
    /// Entry counts for the synthetic scaling archives.
    pub entries: Vec<usize>,
    /// Distant target pages sampled per archive.
    pub samples: usize,
    /// Edge in pixels of each square noise PNG target.
    pub edge: u32,
    /// Hard upper bound in bytes for any generated archive.
    max_archive_bytes: u64,
    /// Delay from Block 0 read entry before raising the wall-clock in-flight cancel
    /// (`Duration::ZERO` disables the wall-clock cancel control).
    pub cancel_after: Duration,
    /// Modeled link profile used for the side-by-side baseline (never alters `Link`).
    pub compare_profile: LinkProfile,
}

impl MountConfig {
    /// Parses CLI arguments after the `mount` subcommand:
    /// `--source DIR --mount DIR [--entries A,B] [--samples N] [--edge PX]
    /// [--max-archive-mib MIB] [--cancel-after-ms MS] [--link-rtt-ms MS]
    /// [--link-mib-s MIB_S]`.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error for missing required flags, unknown flags,
    /// unparseable numbers, or out-of-range values.
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut source: Option<PathBuf> = None;
        let mut mount: Option<PathBuf> = None;
        let mut entries = vec![10_000, 100_000, 1_000_000];
        let mut samples = 12_usize;
        let mut edge = 1024_u32;
        let mut max_archive_mib = MAX_ARCHIVE_MIB;
        let mut cancel_after_ms = DEFAULT_CANCEL_AFTER_MS;
        let mut link_rtt_ms = 40_u64;
        let mut link_mib_s = 20_u64;

        let mut args = args.into_iter();
        while let Some(flag) = args.next() {
            let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
            let bad = |_| format!("{flag} {value}: not a valid number");
            match flag.as_str() {
                "--source" => source = Some(PathBuf::from(value)),
                "--mount" => mount = Some(PathBuf::from(value)),
                "--entries" => {
                    entries = value
                        .split(',')
                        .map(|part| part.parse::<usize>().map_err(bad))
                        .collect::<Result<Vec<_>, _>>()?;
                }
                "--samples" => samples = value.parse().map_err(bad)?,
                "--edge" => edge = value.parse().map_err(bad)?,
                "--max-archive-mib" => max_archive_mib = value.parse().map_err(bad)?,
                "--cancel-after-ms" => cancel_after_ms = value.parse().map_err(bad)?,
                "--link-rtt-ms" => link_rtt_ms = value.parse().map_err(bad)?,
                "--link-mib-s" => link_mib_s = value.parse().map_err(bad)?,
                other => return Err(format!("unknown mount argument {other}")),
            }
        }

        let source = source.ok_or_else(|| "--source DIR is required".to_owned())?;
        let mount = mount.ok_or_else(|| "--mount DIR is required".to_owned())?;
        if entries.is_empty() || entries.iter().any(|&n| n < 2) {
            return Err("every --entries value must be at least 2".to_owned());
        }
        if samples == 0 || edge == 0 {
            return Err("--samples and --edge must be at least 1".to_owned());
        }
        if !(1..=MAX_ARCHIVE_MIB).contains(&max_archive_mib) {
            return Err(format!(
                "--max-archive-mib must be between 1 and {MAX_ARCHIVE_MIB}"
            ));
        }
        if link_mib_s == 0 {
            return Err("--link-mib-s must be at least 1".to_owned());
        }
        let bytes_per_second = link_mib_s
            .checked_mul(BYTES_PER_MIB)
            .ok_or_else(|| "--link-mib-s overflows u64 bytes/s".to_owned())?;

        Ok(Self {
            source,
            mount,
            entries,
            samples,
            edge,
            max_archive_bytes: max_archive_mib * BYTES_PER_MIB,
            cancel_after: Duration::from_millis(cancel_after_ms),
            compare_profile: LinkProfile {
                rtt: Duration::from_millis(link_rtt_ms),
                bytes_per_second,
                max_read: lt_source::MAX_READ_AT,
            },
        })
    }
}

/// Conservative upper bound on the byte size of a stored PNG scaling archive.
///
/// Accounts for local headers (46 B), central directory entries (62 B), 1×1 PNG
/// fillers (<= 80 B), uncompressed-noise PNG targets with scanline filter bytes
/// and deflate stored-block overhead, plus ZIP64 end records.
///
/// # Errors
///
/// Returns an error if the estimate overflows `u64`.
pub fn estimate_archive_bytes(entries: usize, targets: usize, edge: u32) -> Result<u64, String> {
    let entries_u64 = u64::try_from(entries).map_err(|_| "entry count overflows u64".to_owned())?;
    let targets_u64 =
        u64::try_from(targets.min(entries)).map_err(|_| "target count overflows u64".to_owned())?;
    let edge_u64 = u64::from(edge);
    let pixels = edge_u64
        .checked_mul(edge_u64)
        .ok_or_else(|| "target pixel count overflows u64".to_owned())?;
    // 1 filter byte per scanline + deflate/PNG chunk slack + ZIP headers.
    let per_target = pixels
        .checked_add(edge_u64)
        .and_then(|v| v.checked_add(pixels / 64))
        .and_then(|v| v.checked_add(4096))
        .ok_or_else(|| "target byte estimate overflows u64".to_owned())?;
    let per_filler = 46_u64 + 62 + 80;
    let fillers = entries_u64.saturating_sub(targets_u64);
    fillers
        .checked_mul(per_filler)
        .and_then(|v| v.checked_add(targets_u64.checked_mul(per_target)?))
        .and_then(|v| v.checked_add(4096))
        .ok_or_else(|| "archive byte estimate overflows u64".to_owned())
}

/// Deterministic non-monotonic index order for `0..len`, alternating from the
/// back and front so consecutive distant targets jump across offsets rather
/// than feeding sequential VFS/CIFS readahead.
#[must_use]
pub fn non_monotonic_order(len: usize) -> Vec<usize> {
    let mut order = Vec::with_capacity(len);
    let mut low = 0;
    let mut high = len;
    while low < high {
        high -= 1;
        order.push(high);
        if low < high {
            order.push(low);
            low += 1;
        }
    }
    order
}

/// Human-readable Linux filesystem type label for `fstatfs` `f_type` magic values.
#[must_use]
pub const fn fs_type_name(f_type: u64) -> &'static str {
    match f_type {
        0xFE53_4D42 => "smb2",
        0xFF53_4D42 => "cifs",
        0x517B => "smb",
        0x6969 => "nfs",
        0x6573_5546 => "fuse",
        0x0102_1997 => "9p",
        0x00C3_6400 => "ceph",
        0x5346_414F => "afs",
        0x0102_1994 => "tmpfs",
        0x8584_58F6 => "ramfs",
        0xEF53 => "ext4",
        0x5846_5342 => "xfs",
        0x9123_683E => "btrfs",
        0x794C_7630 => "overlayfs",
        _ => "unknown",
    }
}

/// Allowlisted safe mount options parsed from Linux `/proc/self/mountinfo`.
///
/// When `mount_id` (from `statx(STATX_MNT_ID)`) is `Some(id)`, selects the
/// exact mount entry so multiple mount IDs sharing one device (`major:minor`,
/// such as an `ro` bind mount over an `rw` superblock) are resolved accurately.
/// When `mount_id` is `None`, falls back to matching `major:minor` only if all
/// matching mount IDs agree on effective `ro`/`rw` (otherwise `fs_rdonly` from
/// `fstatfs` supplies the per-handle effective `ro`/`rw` flag).
///
/// Effective access mode is `ro` if either the per-mount VFS options or the
/// superblock options (or `fs_rdonly`) restrict it, and `rw` otherwise; `ro`
/// and `rw` are never emitted together. Never returns paths, host addresses,
/// share names, usernames, or credentials.
#[must_use]
pub fn parse_mountinfo_options(
    mountinfo: &str,
    mount_id: Option<u64>,
    major: u64,
    minor: u64,
    fs_rdonly: Option<bool>,
) -> Vec<String> {
    let needle_dev = format!("{major}:{minor}");
    let mut matched: Vec<(&str, &str)> = Vec::new();
    for line in mountinfo.lines() {
        let mut fields = line.split(' ');
        let Some(id_str) = fields.next() else {
            continue;
        };
        let Some(_parent_id) = fields.next() else {
            continue;
        };
        let Some(dev) = fields.next() else {
            continue;
        };
        if let Some(target_id) = mount_id {
            if id_str.parse::<u64>().ok() != Some(target_id) {
                continue;
            }
        } else if dev != needle_dev {
            continue;
        }
        let Some(_root) = fields.next() else {
            continue;
        };
        let Some(_mount_point) = fields.next() else {
            continue;
        };
        let Some(mount_opts) = fields.next() else {
            continue;
        };
        let super_opts = line
            .split_once(" - ")
            .and_then(|(_, rest)| rest.split(' ').nth(2))
            .unwrap_or("");
        matched.push((mount_opts, super_opts));
        if mount_id.is_some() {
            break;
        }
    }

    if matched.is_empty() {
        return match fs_rdonly {
            Some(true) => vec!["ro".to_owned()],
            Some(false) => vec!["rw".to_owned()],
            None => Vec::new(),
        };
    }

    let mut out = Vec::new();
    let effective_modes: Vec<Option<bool>> = matched
        .iter()
        .map(|(m_opts, s_opts)| effective_ro_from_opts(m_opts, s_opts))
        .collect();
    let agreed_ro = if effective_modes.iter().all(|m| *m == effective_modes[0]) {
        effective_modes[0]
    } else {
        None
    };
    let effective_ro = match (fs_rdonly, agreed_ro) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), _) | (None, Some(false)) => Some(false),
        (None, None) => None,
    };
    match effective_ro {
        Some(true) => out.push("ro".to_owned()),
        Some(false) => out.push("rw".to_owned()),
        None => {}
    }

    // Superblock options are identical across mounts of the same device; per-mount
    // allowlisted options are included when a single mount matched or all agree.
    let (first_mount_opts, first_super_opts) = matched[0];
    let mount_opts_agree = matched.iter().all(|(m, _)| *m == first_mount_opts);
    if mount_opts_agree {
        for opt in first_mount_opts.split(',') {
            if is_safe_mount_option(opt) && !out.iter().any(|seen| seen == opt) {
                out.push(opt.to_owned());
            }
        }
    }
    for opt in first_super_opts.split(',') {
        if is_safe_mount_option(opt) && !out.iter().any(|seen| seen == opt) {
            out.push(opt.to_owned());
        }
    }
    out
}

fn effective_ro_from_opts(mount_opts: &str, super_opts: &str) -> Option<bool> {
    let has = |opts: &str, flag: &str| opts.split(',').any(|opt| opt == flag);
    if has(mount_opts, "ro") || has(super_opts, "ro") {
        Some(true)
    } else if has(mount_opts, "rw") || has(super_opts, "rw") {
        Some(false)
    } else {
        None
    }
}

fn is_safe_mount_option(opt: &str) -> bool {
    matches!(
        opt,
        "multichannel" | "serverino" | "noserverino" | "nobrl" | "posix" | "unix"
    ) || [
        "vers=",
        "cache=",
        "rsize=",
        "wsize=",
        "actimeo=",
        "acregmax=",
        "acdirmax=",
        "rasize=",
        "max_credits=",
        "echo_interval=",
        "handletimeout=",
    ]
    .iter()
    .any(|prefix| opt.starts_with(prefix))
}

/// Filesystem diagnostics captured from the `--source` and `--mount`
/// directories (without touching any archive file before the first-touch open).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountEnv {
    /// Filesystem description for `--source` (e.g. `tmpfs (0x01021994)`).
    pub source_fs: String,
    /// Filesystem description for `--mount` (e.g. `smb2 (0xfe534d42)`).
    pub mount_fs: String,
    /// Allowlisted safe mount options for `--mount` (Linux `/proc/self/mountinfo`).
    pub mount_options: Vec<String>,
    /// True if `--source` and `--mount` canonicalize to the same directory.
    pub same_canonical_dir: bool,
}

fn inspect_env(source: &Path, mount: &Path) -> Result<MountEnv, String> {
    if !source.is_dir() {
        return Err(format!(
            "--source is not an existing directory: {}",
            source.display()
        ));
    }
    if !mount.is_dir() {
        return Err(format!(
            "--mount is not an existing directory: {}",
            mount.display()
        ));
    }
    let same_canonical_dir = match (std::fs::canonicalize(source), std::fs::canonicalize(mount)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    let (source_fs, mount_fs, mount_options) = inspect_os_fs(source, mount);
    Ok(MountEnv {
        source_fs,
        mount_fs,
        mount_options,
        same_canonical_dir,
    })
}

#[cfg(target_os = "linux")]
fn inspect_os_fs(source: &Path, mount: &Path) -> (String, String, Vec<String>) {
    use std::os::linux::fs::MetadataExt as _;

    let fs_label = |path: &Path| -> String {
        std::fs::File::open(path)
            .ok()
            .and_then(|file| rustix::fs::fstatfs(&file).ok())
            .and_then(|stat| u64::try_from(i128::from(stat.f_type) & 0xFFFF_FFFF).ok())
            .map_or_else(
                || "unknown".to_owned(),
                |magic| format!("{} ({magic:#x})", fs_type_name(magic)),
            )
    };
    let mount_id = rustix::fs::statx(
        rustix::fs::CWD,
        mount,
        rustix::fs::AtFlags::empty(),
        rustix::fs::StatxFlags::MNT_ID,
    )
    .ok()
    .and_then(|stx| {
        (stx.stx_mask & rustix::fs::StatxFlags::MNT_ID.bits() != 0).then_some(stx.stx_mnt_id)
    });
    // Linux uapi/linux/statfs.h: ST_RDONLY (0x0001) and ST_VALID (0x0020).
    // The kernel sets ST_RDONLY if either the per-mount VFS flag or superblock is ro.
    const ST_RDONLY: i128 = 0x0001;
    const ST_VALID: i128 = 0x0020;
    let fs_rdonly = std::fs::File::open(mount)
        .ok()
        .and_then(|file| rustix::fs::fstatfs(&file).ok())
        .and_then(|stat| {
            let flags = i128::from(stat.f_flags);
            (flags & ST_VALID != 0).then_some(flags & ST_RDONLY != 0)
        });
    let (text, dev) = std::fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .zip(std::fs::metadata(mount).ok())
        .map(|(text, metadata)| (text, metadata.st_dev()))
        .unwrap_or_default();
    let mount_options = parse_mountinfo_options(
        &text,
        mount_id,
        u64::from(rustix::fs::major(dev)),
        u64::from(rustix::fs::minor(dev)),
        fs_rdonly,
    );
    (fs_label(source), fs_label(mount), mount_options)
}

#[cfg(not(target_os = "linux"))]
fn inspect_os_fs(_source: &Path, _mount: &Path) -> (String, String, Vec<String>) {
    let os = std::env::consts::OS;
    (
        format!("not queried ({os})"),
        format!("not queried ({os})"),
        Vec::new(),
    )
}

/// Client cache state before a seek on `--mount`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Eviction {
    /// First access ever to this newly created file on `--mount`.
    FirstTouch,
    /// `posix_fadvise(DONTNEED)` was requested on Linux; residency is unverified
    /// and kernel dentry/inode/SMB leases may remain warm.
    FadviseRequested,
    /// No client cache eviction was possible (non-Linux or tmpfs/ramfs).
    NotEvicted,
    /// Immediate repeat seek with no cache eviction requested.
    WarmReread,
}

impl Eviction {
    /// Short human-readable label for tables.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::FirstTouch => "first-touch cold",
            Self::FadviseRequested => "fadvise DONTNEED (unverified)",
            Self::NotEvicted => "not evicted",
            Self::WarmReread => "warm reread",
        }
    }
}

/// Bytes, read calls, `ByteSource::read_at` wall time, and total wall time for one phase.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativePhase {
    /// Bytes returned by `ByteSource::read_at`.
    pub bytes: u64,
    /// `ByteSource::read_at` calls issued.
    pub reads: u64,
    /// Wall-clock time spent inside `ByteSource::read_at`.
    pub read_wall: Duration,
    /// Total wall-clock time for the phase (includes `canonicalize`, `open`,
    /// `check_revision` stats, ZIP parsing, and decode CPU).
    pub wall: Duration,
}

impl NativePhase {
    /// Non-`read_at` wall time in this phase (metadata RPCs, `open`, CPU).
    #[must_use]
    pub fn other_wall(&self) -> Duration {
        self.wall.saturating_sub(self.read_wall)
    }
}

/// One metered seek on `--mount` (no simulated link).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeSeek {
    /// Target page requested.
    pub target: Target,
    /// Client cache condition prior to this seek.
    pub eviction: Eviction,
    /// Real [`SeekClass`] reported by `FileSource::seek_class`.
    pub seek_class: SeekClass,
    /// Whether [`lt_format_host::book::PageDecode::serial`] returned `true`.
    pub page_serial: bool,
    /// Whether [`lt_format_host::book::PageDecode::read_guard`] was `Some`.
    pub has_read_guard: bool,
    /// Wall-clock time of the extra `Medium::open` handle open.
    pub medium_open_wall: Duration,
    /// `Book::open_zip` phase.
    pub open: NativePhase,
    /// `Book::seek_page` phase.
    pub directory: NativePhase,
    /// `decode_as_the_reader` phase.
    pub member: NativePhase,
    /// Longest edge of the decoded preview frame.
    pub preview_edge: u32,
    /// Whether the decoded preview matched the ground-truth local page byte-for-byte.
    pub content_ok: bool,
}

impl NativeSeek {
    /// Total bytes returned by `ByteSource::read_at` across all three phases.
    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.open.bytes + self.directory.bytes + self.member.bytes
    }

    /// Total `ByteSource::read_at` calls across all three phases.
    #[must_use]
    pub const fn total_reads(&self) -> u64 {
        self.open.reads + self.directory.reads + self.member.reads
    }

    /// Total wall-clock time spent inside `ByteSource::read_at`.
    #[must_use]
    pub fn total_read_wall(&self) -> Duration {
        self.open.read_wall + self.directory.read_wall + self.member.read_wall
    }

    /// Total wall-clock time from `Book::open_zip` through preview decode.
    #[must_use]
    pub fn total_wall(&self) -> Duration {
        self.open.wall + self.directory.wall + self.member.wall
    }

    /// PLAN §12 byte allowance for this seek (`member_span + directory.size + 512 KiB`).
    #[must_use]
    pub const fn byte_allowance(&self, directory_bytes: u64) -> u64 {
        self.target.member_span + directory_bytes + SLACK_BYTES
    }
}

/// One unmodified `ZipOptions::default()` seek on `--mount` (`medium: None`),
/// isolating `FileSource::open_through`'s second `open(2)` when `Medium` is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UninstrumentedSeek {
    /// Target page requested.
    pub target: Target,
    /// Client cache condition prior to this seek.
    pub eviction: Eviction,
    /// Whether `PageDecode::serial()` returned `true`.
    pub page_serial: bool,
    /// Whether `PageDecode::read_guard()` returned `Some`.
    pub has_read_guard: bool,
    /// Wall-clock time of `Book::open_zip`.
    pub open_wall: Duration,
    /// Wall-clock time of `Book::seek_page`.
    pub seek_wall: Duration,
    /// Wall-clock time of `decode_as_the_reader`.
    pub decode_wall: Duration,
    /// Longest edge of the decoded preview frame.
    pub preview_edge: u32,
    /// Whether the decoded preview matched the ground-truth local page byte-for-byte.
    pub content_ok: bool,
}

impl UninstrumentedSeek {
    /// Total wall-clock time from open through decode.
    #[must_use]
    pub fn total_wall(&self) -> Duration {
        self.open_wall + self.seek_wall + self.decode_wall
    }
}

/// Order-balanced ABBA comparison (`U, M, M, U`) on fresh 1-target files to
/// isolate any extra `open(2)` overhead from `Medium`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbbaProbe {
    /// Entry count of each tiny probe archive.
    pub entries: usize,
    /// Two uninstrumented (`ZipOptions::default()`) first-touch cold + warm pairs.
    pub uninstrumented: Vec<(UninstrumentedSeek, UninstrumentedSeek)>,
    /// Two metered (`Medium` + `TimedSource`) first-touch cold + warm pairs.
    pub metered: Vec<(NativeSeek, NativeSeek)>,
}

/// Result of one native-mount cancellation control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    /// Decode returned `ProviderError::Cancelled`.
    Acknowledged {
        /// Upper bound from publishing `cancelled` to `decode_as_the_reader` returning.
        ack_wall: Duration,
        /// Member-phase `ByteSource::read_at` calls issued.
        member_reads: u64,
        /// Member-phase bytes read before stopping.
        member_bytes: u64,
    },
    /// Decode finished in the timed control.
    Completed {
        /// Total decode wall time.
        decode_wall: Duration,
        /// Member-phase `ByteSource::read_at` calls issued.
        member_reads: u64,
        /// Member-phase bytes read.
        member_bytes: u64,
    },
    /// Control was disabled (`--cancel-after-ms 0`).
    Disabled,
}

/// Position of the timed cancellation flag publication relative to the first inner read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerReadPosition {
    /// Both timestamps bracketing the store fell within the read.
    Inside,
    /// Both timestamps fell before or after the read.
    Outside,
    /// The store's timestamp bracket overlapped a read boundary.
    Indeterminate,
}

/// All three native-mount cancellation controls, each run on its own fresh archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CancelControls {
    /// Full stored span of the target member (30 + name + payload bytes).
    pub member_span: u64,
    /// Real `SeekClass` observed on the mount.
    pub seek_class: SeekClass,
    /// Whether `PageDecode::serial()` was `true`.
    pub page_serial: bool,
    /// Control 1: `cancelled` already `true` before `decode_as_the_reader`.
    pub pre_cancel: CancelOutcome,
    /// Control 2: `cancelled` flipped deterministically after the 1st member `read_at`.
    pub chunk_boundary: CancelOutcome,
    /// Control 3: wall-clock timer anchored to Block 0 `read_at` entry.
    pub in_flight: CancelOutcome,
    /// Position of the timer flag publication relative to the first inner `read_at` span.
    pub timer_read_position: Option<TimerReadPosition>,
    /// Configured delay for Control 3.
    pub cancel_after: Duration,
}

/// Complete measurement results for one `--entries` archive size.
#[derive(Clone, Debug)]
pub struct MountRow {
    /// Entry count in the archive central directory.
    pub entries: u64,
    /// Total archive size in bytes on disk.
    pub archive_bytes: u64,
    /// Central directory size in bytes.
    pub directory_bytes: u64,
    /// Target #1: strictly first-touch client-cold (never pooled with #2..N).
    pub first_touch_cold: NativeSeek,
    /// Immediate warm reread of Target #1.
    pub first_touch_warm: NativeSeek,
    /// Targets #2..N traversed in non-monotonic order with eviction requested.
    pub subsequent_cold: Vec<NativeSeek>,
    /// Immediate warm reread of each subsequent target.
    pub subsequent_warm: Vec<NativeSeek>,
    /// One unmodified `ZipOptions::default()` cold seek at this archive scale.
    pub uninstrumented_cold: UninstrumentedSeek,
    /// Immediate warm reread of the unmodified seek.
    pub uninstrumented_warm: UninstrumentedSeek,
    /// Modeled `Link` baseline across the exact same archive and targets.
    pub modeled: Vec<Seek>,
}

/// Full native mount measurement report.
#[derive(Clone, Debug)]
pub struct MountReport {
    /// Directory-level filesystem and mount diagnostics.
    pub env: MountEnv,
    /// Modeled link profile used for comparison.
    pub compare_profile: LinkProfile,
    /// One row per configured `--entries` archive size.
    pub rows: Vec<MountRow>,
    /// Order-balanced ABBA comparison of `ZipOptions::default()` vs `Medium`.
    pub abba: AbbaProbe,
    /// Native mount cancellation controls.
    pub cancels: CancelControls,
}

enum CancelHook {
    None,
    AfterFirstRead {
        armed: Arc<AtomicBool>,
        cancelled: Arc<AtomicBool>,
        raised_at: Arc<Mutex<Option<Instant>>>,
    },
    NotifyOnFirstRead {
        armed: Arc<AtomicBool>,
        signal: Arc<(Mutex<TimerState>, Condvar)>,
    },
}

struct TimedSource<S> {
    inner: S,
    reads: AtomicU64,
    bytes: AtomicU64,
    read_nanos: AtomicU64,
    hook: CancelHook,
}

impl<S> TimedSource<S> {
    fn new(inner: S, hook: CancelHook) -> Self {
        Self {
            inner,
            reads: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            read_nanos: AtomicU64::new(0),
            hook,
        }
    }

    fn take_phase(&self, wall: Duration) -> NativePhase {
        let reads = self.reads.swap(0, Ordering::Relaxed);
        let bytes = self.bytes.swap(0, Ordering::Relaxed);
        let read_nanos = self.read_nanos.swap(0, Ordering::Relaxed);
        NativePhase {
            bytes,
            reads,
            read_wall: Duration::from_nanos(read_nanos),
            wall,
        }
    }
}

impl<S: ByteSource> ByteSource for TimedSource<S> {
    fn len(&self) -> Option<u64> {
        self.inner.len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let first_read_signal = if let CancelHook::NotifyOnFirstRead { armed, signal } = &self.hook
            && armed.swap(false, Ordering::AcqRel)
        {
            let (lock, cvar) = &**signal;
            let mut state = lock.lock().expect("timer lock");
            state.armed_at = Some(Instant::now());
            cvar.notify_one();
            Some(signal)
        } else {
            None
        };
        self.reads.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let result = self.inner.read_at(offset, buf);
        let finished = Instant::now();
        let elapsed_nanos = u64::try_from((finished - started).as_nanos()).unwrap_or(u64::MAX);
        if let Some(signal) = first_read_signal {
            signal.0.lock().expect("timer lock").first_read = Some((started, finished));
        }
        self.read_nanos.fetch_add(elapsed_nanos, Ordering::Relaxed);
        if let Ok(count) = result {
            self.bytes.fetch_add(count as u64, Ordering::Relaxed);
        }
        if let CancelHook::AfterFirstRead {
            armed,
            cancelled,
            raised_at,
        } = &self.hook
            && armed.swap(false, Ordering::AcqRel)
        {
            *raised_at.lock().expect("raised_at lock") = Some(Instant::now());
            cancelled.store(true, Ordering::Release);
        }
        result
    }

    fn seek_class(&self) -> SeekClass {
        self.inner.seek_class()
    }
}

#[derive(Default)]
struct TimerState {
    armed_at: Option<Instant>,
    first_read: Option<(Instant, Instant)>,
    done: bool,
    publication: Option<(Instant, Instant)>,
}

impl TimerState {
    fn publication_position(&self) -> Option<TimerReadPosition> {
        let (start, end) = self.first_read?;
        let (before, after) = self.publication?;
        Some(if after < start || end < before {
            TimerReadPosition::Outside
        } else if start < before && after < end {
            TimerReadPosition::Inside
        } else {
            TimerReadPosition::Indeterminate
        })
    }
}

struct InFlightTimer {
    signal: Arc<(Mutex<TimerState>, Condvar)>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl InFlightTimer {
    fn spawn(delay: Duration, cancelled: Arc<AtomicBool>) -> Self {
        let signal = Arc::new((Mutex::new(TimerState::default()), Condvar::new()));
        let worker_signal = Arc::clone(&signal);
        let handle = std::thread::spawn(move || {
            Self::wait_and_publish(&worker_signal, delay, &cancelled);
        });
        Self {
            signal,
            handle: Some(handle),
        }
    }

    fn wait_and_publish(
        signal: &(Mutex<TimerState>, Condvar),
        delay: Duration,
        cancelled: &AtomicBool,
    ) {
        let (lock, cvar) = signal;
        let state = lock.lock().expect("timer lock");
        let state = cvar
            .wait_while(state, |state| state.armed_at.is_none() && !state.done)
            .expect("timer wait");
        let Some(armed_at) = state.armed_at else {
            return;
        };
        let remaining = delay.saturating_sub(armed_at.elapsed());
        let (mut state, _) = cvar
            .wait_timeout_while(state, remaining, |state| !state.done)
            .expect("timer timeout");
        if !state.done {
            let before = Instant::now();
            cancelled.store(true, Ordering::Release);
            state.publication = Some((before, Instant::now()));
        }
    }

    fn signal(&self) -> Arc<(Mutex<TimerState>, Condvar)> {
        Arc::clone(&self.signal)
    }

    fn finish(mut self) -> TimerState {
        self.stop();
        std::mem::take(&mut *self.signal.0.lock().expect("timer lock"))
    }

    fn stop(&mut self) {
        {
            let (lock, cvar) = &*self.signal;
            let mut state = lock.lock().expect("timer lock");
            state.done = true;
            cvar.notify_one();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for InFlightTimer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Flushes a freshly written archive using a write handle (required on Windows
/// `FlushFileBuffers`, which rejects read-only handles) and closes it.
fn sync_archive(path: &Path) -> Result<(), String> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| format!("reopen archive for sync {}: {error}", path.display()))?;
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(format!("sync archive {}: {error}", path.display())),
    }
}

/// Verifies file size, member name, preview dimensions, and byte-for-byte
/// pixel equality across cold, warm, and local reference decodes.
///
/// # Errors
///
/// Returns a descriptive mismatch string if any check fails.
#[allow(clippy::too_many_arguments)]
pub fn verify_decoded(
    expected_len: u64,
    opened_len: u64,
    expected_name: &str,
    page_name: &str,
    expected_edge: u32,
    cold: &DecodedPage,
    warm: Option<&DecodedPage>,
    reference: &DecodedPage,
) -> Result<(), String> {
    if opened_len != expected_len {
        return Err(format!(
            "mount file length mismatch: expected {expected_len} B, got {opened_len} B"
        ));
    }
    if page_name != expected_name {
        return Err(format!(
            "page name mismatch: expected {expected_name}, got {page_name}"
        ));
    }
    let cold_edge = cold.frame.shape.width.max(cold.frame.shape.height);
    if cold_edge != expected_edge {
        return Err(format!(
            "preview edge mismatch for {expected_name}: expected {expected_edge} px, got {cold_edge} px"
        ));
    }
    if let Some(warm) = warm
        && cold.frame != warm.frame
    {
        return Err(format!(
            "warm reread frame diverged from cold frame for {expected_name}"
        ));
    }
    if cold.frame != reference.frame {
        return Err(format!(
            "mount decoded frame diverged from local source frame for {expected_name}"
        ));
    }
    Ok(())
}

fn decode_reference(archive: &Archive, target: Target) -> Result<DecodedPage, String> {
    let book = Book::open_zip(&archive.path, stills(), &ZipOptions::default())
        .map_err(|error| format!("local reference open failed: {error}"))?;
    let name = archive.member_name(target);
    let page = book
        .seek_page(name.as_bytes(), 0)
        .map_err(|error| format!("local reference seek {name} failed: {error}"))?
        .ok_or_else(|| format!("local reference missing {name}"))?;
    decode_as_the_reader(&page, &Arc::new(AtomicBool::new(false)))
        .map_err(|error| format!("local reference decode {name} failed: {error}"))
}

fn format_mount_open_error(error: BookError, mount_path: &Path, first_touch: bool) -> String {
    if first_touch
        && matches!(&error, BookError::File(io_err) if io_err.kind() == io::ErrorKind::NotFound)
    {
        return format!(
            "mount path not found ({}): --mount did not expose the synthetic archive written under --source ({error})",
            mount_path.display()
        );
    }
    format!("open_zip on mount failed: {error}")
}

fn verify_classification(
    expected: SeekClass,
    observed: Option<SeekClass>,
    serial: bool,
    guarded: bool,
) -> Result<(), String> {
    let expect_serial = expected == SeekClass::Sequential;
    if observed.is_some_and(|class| class != expected)
        || serial != expect_serial
        || guarded != expect_serial
    {
        return Err(format!(
            "expected {expected:?} seek class, serial={expect_serial} and guard={expect_serial}. Observed class={observed:?}, serial={serial}, guard={guarded}"
        ));
    }
    Ok(())
}

fn measure_native_seek(
    mount_path: &Path,
    archive: &Archive,
    target: Target,
    eviction: Eviction,
    expected_class: SeekClass,
) -> Result<(NativeSeek, DecodedPage, u64, String), String> {
    type MeterSlot = Arc<Mutex<Option<(Arc<TimedSource<FileSource>>, Duration)>>>;
    let meter: MeterSlot = Arc::default();
    let options = ZipOptions {
        medium: Some(Medium::new({
            let meter = Arc::clone(&meter);
            move |path| {
                let open_start = Instant::now();
                let source = FileSource::open(path)?;
                let open_wall = open_start.elapsed();
                let timed = Arc::new(TimedSource::new(source, CancelHook::None));
                *meter.lock().expect("meter lock") = Some((Arc::clone(&timed), open_wall));
                Ok(timed as Arc<dyn ByteSource>)
            }
        })),
        ..ZipOptions::default()
    };

    let member_name = archive.member_name(target);
    let first_touch = eviction == Eviction::FirstTouch;

    // Tightly scope Book, PageDecode, and the captured TimedSource so every OS
    // handle on `--mount` is closed before returning.
    let (seek, decoded, opened_len, page_name) = {
        let open_start = Instant::now();
        let book = Book::open_zip(mount_path, stills(), &options)
            .map_err(|error| format_mount_open_error(error, mount_path, first_touch))?;
        let open_wall = open_start.elapsed();
        let (timed, medium_open_wall) = meter
            .lock()
            .expect("meter lock")
            .take()
            .ok_or_else(|| "medium opener was not called".to_owned())?;
        let seek_class = timed.seek_class();
        let open = timed.take_phase(open_wall);

        let seek_start = Instant::now();
        let page = book
            .seek_page(member_name.as_bytes(), 0)
            .map_err(|error| format!("seek_page({member_name}) on mount failed: {error}"))?
            .ok_or_else(|| format!("seek_page({member_name}) returned None on mount"))?;
        let seek_wall = seek_start.elapsed();
        let directory = timed.take_phase(seek_wall);

        let page_serial = page.serial();
        let has_read_guard = page.read_guard().is_some();
        verify_classification(
            expected_class,
            Some(seek_class),
            page_serial,
            has_read_guard,
        )?;
        let opened_len = page.root().stamp.size;
        let page_name = page.name().to_owned();

        let decode_start = Instant::now();
        let decoded = decode_as_the_reader(&page, &Arc::new(AtomicBool::new(false)))
            .map_err(|error| format!("decode({member_name}) on mount failed: {error}"))?;
        let decode_wall = decode_start.elapsed();
        let member = timed.take_phase(decode_wall);
        let preview_edge = decoded.frame.shape.width.max(decoded.frame.shape.height);

        drop(page);
        drop(book);
        drop(timed);

        (
            NativeSeek {
                target,
                eviction,
                seek_class,
                page_serial,
                has_read_guard,
                medium_open_wall,
                open,
                directory,
                member,
                preview_edge,
                content_ok: true,
            },
            decoded,
            opened_len,
            page_name,
        )
    };
    let allowed = seek.byte_allowance(archive.directory.size);
    if seek.total_bytes() > allowed {
        return Err(format!(
            "seek for {member_name} returned {} bytes, exceeding the {allowed}-byte allowance",
            seek.total_bytes()
        ));
    }
    Ok((seek, decoded, opened_len, page_name))
}

fn measure_uninstrumented_seek(
    mount_path: &Path,
    archive: &Archive,
    target: Target,
    eviction: Eviction,
    expected_class: SeekClass,
) -> Result<(UninstrumentedSeek, DecodedPage, u64, String), String> {
    let member_name = archive.member_name(target);
    let first_touch = eviction == Eviction::FirstTouch;

    let open_start = Instant::now();
    let book = Book::open_zip(mount_path, stills(), &ZipOptions::default())
        .map_err(|error| format_mount_open_error(error, mount_path, first_touch))?;
    let open_wall = open_start.elapsed();

    let seek_start = Instant::now();
    let page = book
        .seek_page(member_name.as_bytes(), 0)
        .map_err(|error| {
            format!("uninstrumented seek_page({member_name}) on mount failed: {error}")
        })?
        .ok_or_else(|| format!("uninstrumented seek_page({member_name}) returned None"))?;
    let seek_wall = seek_start.elapsed();

    let page_serial = page.serial();
    let has_read_guard = page.read_guard().is_some();
    verify_classification(expected_class, None, page_serial, has_read_guard)?;
    let opened_len = page.root().stamp.size;
    let page_name = page.name().to_owned();

    let decode_start = Instant::now();
    let decoded = decode_as_the_reader(&page, &Arc::new(AtomicBool::new(false)))
        .map_err(|error| format!("uninstrumented decode({member_name}) failed: {error}"))?;
    let decode_wall = decode_start.elapsed();
    let preview_edge = decoded.frame.shape.width.max(decoded.frame.shape.height);

    drop(page);
    drop(book);

    Ok((
        UninstrumentedSeek {
            target,
            eviction,
            page_serial,
            has_read_guard,
            open_wall,
            seek_wall,
            decode_wall,
            preview_edge,
            content_ok: true,
        },
        decoded,
        opened_len,
        page_name,
    ))
}

fn build_bounded_archive(
    source_dir: &Path,
    file_name: &str,
    entries: usize,
    samples: usize,
    seed: u64,
    edge: u32,
    max_archive_bytes: u64,
) -> Result<Archive, String> {
    let target_count = samples.min(distant_range(entries).len());
    let estimate = estimate_archive_bytes(entries, target_count, edge)?;
    if estimate > max_archive_bytes {
        return Err(format!(
            "estimated archive size ({:.1} MiB for {entries} entries, {target_count} targets at {edge}px) exceeds cap ({:.1} MiB)",
            estimate as f64 / (1024.0 * 1024.0),
            max_archive_bytes as f64 / (1024.0 * 1024.0),
        ));
    }
    let path = source_dir.join(file_name);
    let spec = ArchiveSpec::png(entries, distant_ordinals(entries, target_count, seed), edge);
    let archive = build(&path, &spec)
        .map_err(|error| format!("build archive {}: {error}", path.display()))?;
    if archive.len > max_archive_bytes {
        let _ = std::fs::remove_file(&archive.path);
        return Err(format!(
            "built archive {} is {:.1} MiB, exceeding cap ({:.1} MiB)",
            archive.path.display(),
            archive.len as f64 / (1024.0 * 1024.0),
            max_archive_bytes as f64 / (1024.0 * 1024.0),
        ));
    }
    sync_archive(&archive.path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&archive.path, std::fs::Permissions::from_mode(0o644)).map_err(
            |error| {
                format!(
                    "set archive permissions {}: {error}",
                    archive.path.display()
                )
            },
        )?;
    }
    Ok(archive)
}

fn remove_archive(path: &Path) -> Result<(), String> {
    std::fs::remove_file(path)
        .map_err(|error| format!("remove temporary archive {}: {error}", path.display()))
}

fn probe_eviction(mount_path: &Path) -> Eviction {
    if evict_cache(mount_path) {
        Eviction::FadviseRequested
    } else {
        Eviction::NotEvicted
    }
}

fn run_abba_probe(
    source_dir: &Path,
    mount_dir: &Path,
    config: &MountConfig,
    expected_class: SeekClass,
) -> Result<AbbaProbe, String> {
    let probe_entries = config
        .entries
        .iter()
        .copied()
        .min()
        .unwrap_or(10_000)
        .min(10_000);
    let expected_edge = config.edge.min(1024);
    let mut uninstrumented = Vec::with_capacity(2);
    let mut metered = Vec::with_capacity(2);

    // Order-balanced ABBA: U, M, M, U — each on a fresh 1-target file, deleted immediately.
    for (idx, is_metered) in [false, true, true, false].into_iter().enumerate() {
        let file_name = format!("abba-{idx}-{probe_entries}.zip");
        let archive = build_bounded_archive(
            source_dir,
            &file_name,
            probe_entries,
            1,
            17,
            config.edge,
            config.max_archive_bytes,
        )?;
        let mount_path = mount_dir.join(&file_name);
        let target = archive.targets[0];
        let member_name = archive.member_name(target);

        let result = (|| -> Result<(), String> {
            if is_metered {
                let (cold, cold_page, cold_len, cold_name) = measure_native_seek(
                    &mount_path,
                    &archive,
                    target,
                    Eviction::FirstTouch,
                    expected_class,
                )?;
                let (warm, warm_page, warm_len, warm_name) = measure_native_seek(
                    &mount_path,
                    &archive,
                    target,
                    Eviction::WarmReread,
                    expected_class,
                )?;
                let reference = decode_reference(&archive, target)?;
                verify_decoded(
                    archive.len,
                    cold_len,
                    &member_name,
                    &cold_name,
                    expected_edge,
                    &cold_page,
                    Some(&warm_page),
                    &reference,
                )?;
                verify_decoded(
                    archive.len,
                    warm_len,
                    &member_name,
                    &warm_name,
                    expected_edge,
                    &warm_page,
                    None,
                    &reference,
                )?;
                metered.push((cold, warm));
            } else {
                let (cold, cold_page, cold_len, cold_name) = measure_uninstrumented_seek(
                    &mount_path,
                    &archive,
                    target,
                    Eviction::FirstTouch,
                    expected_class,
                )?;
                let (warm, warm_page, warm_len, warm_name) = measure_uninstrumented_seek(
                    &mount_path,
                    &archive,
                    target,
                    Eviction::WarmReread,
                    expected_class,
                )?;
                let reference = decode_reference(&archive, target)?;
                verify_decoded(
                    archive.len,
                    cold_len,
                    &member_name,
                    &cold_name,
                    expected_edge,
                    &cold_page,
                    Some(&warm_page),
                    &reference,
                )?;
                verify_decoded(
                    archive.len,
                    warm_len,
                    &member_name,
                    &warm_name,
                    expected_edge,
                    &warm_page,
                    None,
                    &reference,
                )?;
                uninstrumented.push((cold, warm));
            }
            Ok(())
        })();
        remove_archive(&archive.path)?;
        result?;
    }

    Ok(AbbaProbe {
        entries: probe_entries,
        uninstrumented,
        metered,
    })
}

type DynMeterSlot = Arc<Mutex<Option<Arc<TimedSource<Arc<dyn ByteSource>>>>>>;

fn run_cancel_controls_with<F>(
    source_dir: &Path,
    mount_dir: &Path,
    entries: usize,
    edge: u32,
    max_archive_bytes: u64,
    cancel_after: Duration,
    open_source: F,
) -> Result<CancelControls, String>
where
    F: Fn(&Path) -> io::Result<Arc<dyn ByteSource>> + Send + Sync + Clone + 'static,
{
    // Control 1: Pre-cancelled before decode_as_the_reader (fresh archive).
    let (pre_cancel, member_span, seek_class, page_serial) = {
        let file_name = format!("cancel-pre-{entries}.zip");
        let archive = build_bounded_archive(
            source_dir,
            &file_name,
            entries,
            1,
            41,
            edge,
            max_archive_bytes,
        )?;
        let mount_path = mount_dir.join(&file_name);
        let target = archive.targets[0];
        let member_name = archive.member_name(target);
        let res = (|| -> Result<(CancelOutcome, u64, SeekClass, bool), String> {
            let meter: DynMeterSlot = Arc::default();
            let options = ZipOptions {
                medium: Some(Medium::new({
                    let meter = Arc::clone(&meter);
                    let open_source = open_source.clone();
                    move |path| {
                        let timed =
                            Arc::new(TimedSource::new(open_source(path)?, CancelHook::None));
                        *meter.lock().expect("meter") = Some(Arc::clone(&timed));
                        Ok(timed as Arc<dyn ByteSource>)
                    }
                })),
                ..ZipOptions::default()
            };
            let book = Book::open_zip(&mount_path, stills(), &options)
                .map_err(|error| format_mount_open_error(error, &mount_path, true))?;
            let timed = meter
                .lock()
                .expect("meter")
                .take()
                .ok_or_else(|| "cancel pre-check medium not invoked".to_owned())?;
            let seek_class = timed.seek_class();
            let page = book
                .seek_page(member_name.as_bytes(), 0)
                .map_err(|error| format!("cancel pre-check seek failed: {error}"))?
                .ok_or_else(|| "cancel pre-check target missing".to_owned())?;
            let page_serial = page.serial();
            let _ = timed.take_phase(Duration::ZERO);
            let cancelled = Arc::new(AtomicBool::new(true));
            let started = Instant::now();
            let outcome = decode_as_the_reader(&page, &cancelled);
            let ack_wall = started.elapsed();
            let phase = timed.take_phase(ack_wall);
            drop(page);
            drop(book);
            drop(timed);
            match outcome {
                Err(BookError::Provider(ProviderError::Cancelled)) => Ok((
                    CancelOutcome::Acknowledged {
                        ack_wall,
                        member_reads: phase.reads,
                        member_bytes: phase.bytes,
                    },
                    target.member_span,
                    seek_class,
                    page_serial,
                )),
                Ok(_) => Err("pre-cancelled decode unexpectedly succeeded".to_owned()),
                Err(error) => Err(format!("pre-cancelled decode failed unexpectedly: {error}")),
            }
        })();
        remove_archive(&archive.path)?;
        res?
    };

    // Control 2: Deterministic chunk-boundary cancel right after the 1st member read.
    let chunk_boundary = {
        let file_name = format!("cancel-chunk-{entries}.zip");
        let archive = build_bounded_archive(
            source_dir,
            &file_name,
            entries,
            1,
            41,
            edge,
            max_archive_bytes,
        )?;
        let mount_path = mount_dir.join(&file_name);
        let target = archive.targets[0];
        let member_name = archive.member_name(target);
        let res = (|| -> Result<CancelOutcome, String> {
            let armed = Arc::new(AtomicBool::new(false));
            let cancelled = Arc::new(AtomicBool::new(false));
            let raised_at: Arc<Mutex<Option<Instant>>> = Arc::default();
            let meter: DynMeterSlot = Arc::default();
            let options = ZipOptions {
                medium: Some(Medium::new({
                    let meter = Arc::clone(&meter);
                    let armed = Arc::clone(&armed);
                    let cancelled = Arc::clone(&cancelled);
                    let raised_at = Arc::clone(&raised_at);
                    let open_source = open_source.clone();
                    move |path| {
                        let timed = Arc::new(TimedSource::new(
                            open_source(path)?,
                            CancelHook::AfterFirstRead {
                                armed: Arc::clone(&armed),
                                cancelled: Arc::clone(&cancelled),
                                raised_at: Arc::clone(&raised_at),
                            },
                        ));
                        *meter.lock().expect("meter") = Some(Arc::clone(&timed));
                        Ok(timed as Arc<dyn ByteSource>)
                    }
                })),
                ..ZipOptions::default()
            };
            let book = Book::open_zip(&mount_path, stills(), &options)
                .map_err(|error| format_mount_open_error(error, &mount_path, true))?;
            let timed = meter
                .lock()
                .expect("meter")
                .take()
                .ok_or_else(|| "chunk cancel medium not invoked".to_owned())?;
            let page = book
                .seek_page(member_name.as_bytes(), 0)
                .map_err(|error| format!("chunk cancel seek failed: {error}"))?
                .ok_or_else(|| "chunk cancel target missing".to_owned())?;
            let _ = timed.take_phase(Duration::ZERO);
            // Arm only after open + seek_page so the trigger fires on the 1st member read.
            armed.store(true, Ordering::Release);
            let started = Instant::now();
            let outcome = decode_as_the_reader(&page, &cancelled);
            let returned_at = Instant::now();
            let phase = timed.take_phase(returned_at.saturating_duration_since(started));
            drop(page);
            drop(book);
            drop(timed);
            let ack_wall = raised_at
                .lock()
                .expect("raised_at")
                .map_or(phase.wall, |at| returned_at.saturating_duration_since(at));
            match outcome {
                Err(BookError::Provider(ProviderError::Cancelled)) => {
                    Ok(CancelOutcome::Acknowledged {
                        ack_wall,
                        member_reads: phase.reads,
                        member_bytes: phase.bytes,
                    })
                }
                Ok(_) => Err("chunk-boundary cancel decode unexpectedly succeeded".to_owned()),
                Err(error) => Err(format!(
                    "chunk-boundary cancel failed unexpectedly: {error}"
                )),
            }
        })();
        remove_archive(&archive.path)?;
        res?
    };

    // Control 3: Wall-clock in-flight cancel anchored to Block 0 read_at entry.
    let (in_flight, timer_read_position) = if cancel_after.is_zero() {
        (CancelOutcome::Disabled, None)
    } else {
        let file_name = format!("cancel-inflight-{entries}.zip");
        let archive = build_bounded_archive(
            source_dir,
            &file_name,
            entries,
            1,
            41,
            edge,
            max_archive_bytes,
        )?;
        let mount_path = mount_dir.join(&file_name);
        let target = archive.targets[0];
        let member_name = archive.member_name(target);
        let res = (|| -> Result<(CancelOutcome, Option<TimerReadPosition>), String> {
            let armed = Arc::new(AtomicBool::new(false));
            let cancelled = Arc::new(AtomicBool::new(false));
            let timer = InFlightTimer::spawn(cancel_after, Arc::clone(&cancelled));
            let signal = timer.signal();
            let meter: DynMeterSlot = Arc::default();
            let options = ZipOptions {
                medium: Some(Medium::new({
                    let meter = Arc::clone(&meter);
                    let armed = Arc::clone(&armed);
                    let signal = Arc::clone(&signal);
                    let open_source = open_source.clone();
                    move |path| {
                        let timed = Arc::new(TimedSource::new(
                            open_source(path)?,
                            CancelHook::NotifyOnFirstRead {
                                armed: Arc::clone(&armed),
                                signal: Arc::clone(&signal),
                            },
                        ));
                        *meter.lock().expect("meter") = Some(Arc::clone(&timed));
                        Ok(timed as Arc<dyn ByteSource>)
                    }
                })),
                ..ZipOptions::default()
            };
            let book = Book::open_zip(&mount_path, stills(), &options)
                .map_err(|error| format_mount_open_error(error, &mount_path, true))?;
            let timed = meter
                .lock()
                .expect("meter")
                .take()
                .ok_or_else(|| "in-flight cancel medium not invoked".to_owned())?;
            let page = book
                .seek_page(member_name.as_bytes(), 0)
                .map_err(|error| format!("in-flight cancel seek failed: {error}"))?
                .ok_or_else(|| "in-flight cancel target missing".to_owned())?;
            let _ = timed.take_phase(Duration::ZERO);
            armed.store(true, Ordering::Release);
            let started = Instant::now();
            let outcome = decode_as_the_reader(&page, &cancelled);
            let returned_at = Instant::now();
            let timing = timer.finish();
            let decode_wall = returned_at.saturating_duration_since(started);
            let phase = timed.take_phase(decode_wall);
            drop(page);
            drop(book);
            drop(timed);
            let outcome = match outcome {
                Err(BookError::Provider(ProviderError::Cancelled)) => {
                    let (before, _) = timing
                        .publication
                        .ok_or("decode cancelled before the timer fired")?;
                    let ack_wall = returned_at.saturating_duration_since(before);
                    CancelOutcome::Acknowledged {
                        ack_wall,
                        member_reads: phase.reads,
                        member_bytes: phase.bytes,
                    }
                }
                Ok(_) => CancelOutcome::Completed {
                    decode_wall,
                    member_reads: phase.reads,
                    member_bytes: phase.bytes,
                },
                Err(error) => return Err(format!("timed cancel failed unexpectedly: {error}")),
            };
            Ok((outcome, timing.publication_position()))
        })();
        remove_archive(&archive.path)?;
        res?
    };

    Ok(CancelControls {
        member_span,
        seek_class,
        page_serial,
        pre_cancel,
        chunk_boundary,
        in_flight,
        timer_read_position,
        cancel_after,
    })
}

/// Runs the full native mount measurement suite described by `config`.
///
/// # Errors
///
/// Returns an error if directories are invalid, archive size caps are exceeded,
/// mount visibility, seek classification, serial/guard or content checks
/// fail, or cleanup fails.
pub fn run_measurements(config: &MountConfig) -> Result<MountReport, String> {
    let env = inspect_env(&config.source, &config.mount)?;
    let expected_class = if env.same_canonical_dir {
        SeekClass::Random
    } else {
        SeekClass::Sequential
    };
    let temp = tempfile::Builder::new()
        .prefix("remote-zip-mount-")
        .tempdir_in(&config.source)
        .map_err(|error| {
            format!(
                "create temporary scratch directory under {}: {error}",
                config.source.display()
            )
        })?;
    // Allow read-only share daemons (e.g. smbd) running under a different UID
    // to traverse the synthetic scratch directory; files contain only noise PNGs.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(temp.path(), std::fs::Permissions::from_mode(0o755)).map_err(
            |error| {
                format!(
                    "set scratch directory permissions {}: {error}",
                    temp.path().display()
                )
            },
        )?;
    }
    let leaf = temp
        .path()
        .file_name()
        .ok_or_else(|| "temporary scratch directory has no leaf name".to_owned())?
        .to_owned();
    let mount_dir = config.mount.join(leaf);

    let result = (|| -> Result<MountReport, String> {
        let abba = run_abba_probe(temp.path(), &mount_dir, config, expected_class)?;
        let expected_edge = config.edge.min(1024);
        let mut rows = Vec::with_capacity(config.entries.len());

        for &entries in &config.entries {
            let file_name = format!("png-{entries}.zip");
            let archive = build_bounded_archive(
                temp.path(),
                &file_name,
                entries,
                config.samples,
                7,
                config.edge,
                config.max_archive_bytes,
            )?;
            let mount_path = mount_dir.join(&file_name);

            let row_res = (|| -> Result<MountRow, String> {
                let first_target = archive.targets[0];
                let first_name = archive.member_name(first_target);

                // Target #1: strictly first-touch client-cold + immediate warm reread.
                let (first_touch_cold, cold_page, cold_len, cold_name) = measure_native_seek(
                    &mount_path,
                    &archive,
                    first_target,
                    Eviction::FirstTouch,
                    expected_class,
                )?;
                let (first_touch_warm, warm_page, warm_len, warm_name) = measure_native_seek(
                    &mount_path,
                    &archive,
                    first_target,
                    Eviction::WarmReread,
                    expected_class,
                )?;
                let reference = decode_reference(&archive, first_target)?;
                verify_decoded(
                    archive.len,
                    cold_len,
                    &first_name,
                    &cold_name,
                    expected_edge,
                    &cold_page,
                    Some(&warm_page),
                    &reference,
                )?;
                verify_decoded(
                    archive.len,
                    warm_len,
                    &first_name,
                    &warm_name,
                    expected_edge,
                    &warm_page,
                    None,
                    &reference,
                )?;
                drop(cold_page);
                drop(warm_page);
                drop(reference);

                // Targets #2..N in deterministic non-monotonic order with eviction requested.
                let rest = &archive.targets[1..];
                let mut subsequent_cold = Vec::with_capacity(rest.len());
                let mut subsequent_warm = Vec::with_capacity(rest.len());
                for idx in non_monotonic_order(rest.len()) {
                    let target = rest[idx];
                    let name = archive.member_name(target);
                    let eviction = probe_eviction(&mount_path);
                    let (cold, cold_page, cold_len, cold_name) = measure_native_seek(
                        &mount_path,
                        &archive,
                        target,
                        eviction,
                        expected_class,
                    )?;
                    let (warm, warm_page, warm_len, warm_name) = measure_native_seek(
                        &mount_path,
                        &archive,
                        target,
                        Eviction::WarmReread,
                        expected_class,
                    )?;
                    let reference = decode_reference(&archive, target)?;
                    verify_decoded(
                        archive.len,
                        cold_len,
                        &name,
                        &cold_name,
                        expected_edge,
                        &cold_page,
                        Some(&warm_page),
                        &reference,
                    )?;
                    verify_decoded(
                        archive.len,
                        warm_len,
                        &name,
                        &warm_name,
                        expected_edge,
                        &warm_page,
                        None,
                        &reference,
                    )?;
                    subsequent_cold.push(cold);
                    subsequent_warm.push(warm);
                }

                // Uninstrumented product control at this archive scale (`ZipOptions::default()`).
                let uninst_target = *archive.targets.last().expect("at least one target");
                let uninst_name = archive.member_name(uninst_target);
                let uninst_eviction = probe_eviction(&mount_path);
                let (uninstrumented_cold, cold_page, cold_len, cold_name) =
                    measure_uninstrumented_seek(
                        &mount_path,
                        &archive,
                        uninst_target,
                        uninst_eviction,
                        expected_class,
                    )?;
                let (uninstrumented_warm, warm_page, warm_len, warm_name) =
                    measure_uninstrumented_seek(
                        &mount_path,
                        &archive,
                        uninst_target,
                        Eviction::WarmReread,
                        expected_class,
                    )?;
                let reference = decode_reference(&archive, uninst_target)?;
                verify_decoded(
                    archive.len,
                    cold_len,
                    &uninst_name,
                    &cold_name,
                    expected_edge,
                    &cold_page,
                    Some(&warm_page),
                    &reference,
                )?;
                verify_decoded(
                    archive.len,
                    warm_len,
                    &uninst_name,
                    &warm_name,
                    expected_edge,
                    &warm_page,
                    None,
                    &reference,
                )?;

                // Modeled Link baseline across the exact same archive and targets.
                let modeled = archive
                    .targets
                    .iter()
                    .copied()
                    .map(|target| {
                        distant_seek(&archive, config.compare_profile, target)
                            .map_err(|error| format!("modeled seek failed: {error}"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;

                Ok(MountRow {
                    entries: archive.directory.entry_count,
                    archive_bytes: archive.len,
                    directory_bytes: archive.directory.size,
                    first_touch_cold,
                    first_touch_warm,
                    subsequent_cold,
                    subsequent_warm,
                    uninstrumented_cold,
                    uninstrumented_warm,
                    modeled,
                })
            })();

            remove_archive(&archive.path)?;
            rows.push(row_res?);
        }

        let cancel_entries = config
            .entries
            .iter()
            .copied()
            .min()
            .unwrap_or(10_000)
            .min(10_000);
        let cancels = run_cancel_controls_with(
            temp.path(),
            &mount_dir,
            cancel_entries,
            config.edge,
            config.max_archive_bytes,
            config.cancel_after,
            |path| Ok(Arc::new(FileSource::open(path)?) as Arc<dyn ByteSource>),
        )?;

        Ok(MountReport {
            env,
            compare_profile: config.compare_profile,
            rows,
            abba,
            cancels,
        })
    })();

    let close_res = temp
        .close()
        .map_err(|error| format!("clean up temporary scratch directory: {error}"));
    let report = result?;
    close_res?;
    Ok(report)
}

fn ms1(duration: Duration) -> String {
    format!("{:.1}", duration.as_secs_f64() * 1000.0)
}

fn kib(bytes: u64) -> String {
    format!("{:.0}", bytes as f64 / 1024.0)
}

fn mib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

fn seek_class_label(class: SeekClass) -> &'static str {
    match class {
        SeekClass::Sequential => "Sequential",
        SeekClass::Random => "Random",
    }
}

fn format_cancel_outcome(outcome: CancelOutcome, member_span: u64) -> String {
    match outcome {
        CancelOutcome::Acknowledged {
            ack_wall,
            member_reads,
            member_bytes,
        } => format!(
            "cancelled | {} | {} | {} / {}",
            ms1(ack_wall),
            member_reads,
            kib(member_bytes),
            kib(member_span)
        ),
        CancelOutcome::Completed {
            decode_wall,
            member_reads,
            member_bytes,
        } => format!(
            "completed | {} | {} | {} / {}",
            ms1(decode_wall),
            member_reads,
            kib(member_bytes),
            kib(member_span)
        ),
        CancelOutcome::Disabled => "disabled | - | - | -".to_owned(),
    }
}

/// Renders a [`MountReport`] as Markdown tables with explicit cache-layer,
/// server-storage, and accounting-boundary notes.
#[must_use]
pub fn render_report(report: &MountReport) -> String {
    let mut out = String::from("## Native mount distant-seek verification\n\n");
    let opts = if report.env.mount_options.is_empty() {
        "none reported".to_owned()
    } else {
        report.env.mount_options.join(",")
    };
    let _ = writeln!(out, "- **Source filesystem:** `{}`", report.env.source_fs);
    let _ = writeln!(out, "- **Mount filesystem:** `{}`", report.env.mount_fs);
    let _ = writeln!(out, "- **Mount options (allowlisted):** `{opts}`");
    let _ = writeln!(
        out,
        "- **Same canonical directory:** `{}`",
        if report.env.same_canonical_dir {
            "yes (local smoke check)"
        } else {
            "no"
        }
    );
    let _ = writeln!(
        out,
        "- **Modeled Link comparison:** `{} ms RTT, {} MiB/s` (virtual read time + local decode CPU; `Link` assumptions unchanged)",
        report.compare_profile.rtt.as_millis(),
        report.compare_profile.bytes_per_second >> 20,
    );
    out.push_str(
        "- **Cache & storage boundaries:** `first-touch cold` is the first open of a newly created archive through `--mount`. Subsequent targets traverse in non-monotonic order and request `posix_fadvise(DONTNEED)` on Linux where available. Residency is unverified, and kernel dentry/inode caches and SMB leases may remain warm. `warm reread` repeats the same target immediately with no eviction. The freshly written archive starts with warm server storage. Rows with `n = 1` contain a single observation.\n",
    );
    out.push_str(
        "- **Accounting boundary:** `read_at` counts and bytes reflect Leafturn's `ByteSource::read_at` calls. SMB framing, metadata RPCs, wire splitting and kernel read-ahead are outside those counts. The rest of the wall time includes metadata, parsing and decode. Metering through `Medium` opens a second handle, included in the open phase. Metered seeks check the byte allowance on each sample. For each metered or modeled lane, read counts, phase bytes, member span and allowance come from the seek that returned the most bytes. KiB values are rounded individually. The last column reports pixel verification for native rows and the latency gate for the model.\n\n",
    );

    out.push_str(
        "### Native mount vs modeled Link (cold, eviction-requested, warm, and uninstrumented)\n\n",
    );
    out.push_str(
        "| entries | archive MiB | dir KiB | lane | n | seek class | serial | guard | reads (open/dir/member) | bytes KiB (open/dir/member/total) | member span KiB | total/member span | allowance KiB | read_at ms (p50/p95) | total ms (p50/p95) | check |\n",
    );
    out.push_str(
        "| --- | ---: | ---: | --- | ---: | --- | --- | --- | --- | --- | ---: | ---: | ---: | --- | --- | --- |\n",
    );

    for row in &report.rows {
        // 1. First-touch cold (Target #1, strictly separated).
        write_native_summary_row(
            &mut out,
            row,
            "first-touch cold",
            std::slice::from_ref(&row.first_touch_cold),
        );

        // 2. Subsequent targets (#2..N, non-monotonic, eviction-requested or not evicted).
        if !row.subsequent_cold.is_empty() {
            let label = row.subsequent_cold[0].eviction.label();
            write_native_summary_row(&mut out, row, label, &row.subsequent_cold);
        }

        // 3. Immediate warm reread (all targets).
        let mut all_warm = Vec::with_capacity(1 + row.subsequent_warm.len());
        all_warm.push(row.first_touch_warm);
        all_warm.extend_from_slice(&row.subsequent_warm);
        write_native_summary_row(&mut out, row, "warm reread", &all_warm);

        // 4. Uninstrumented product path (`ZipOptions::default()`, no `Medium`).
        for (label, seek) in [
            (
                format!(
                    "uninstrumented ({})",
                    row.uninstrumented_cold.eviction.label()
                ),
                row.uninstrumented_cold,
            ),
            (
                "uninstrumented (warm reread)".to_owned(),
                row.uninstrumented_warm,
            ),
        ] {
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} | 1 | - | {} | {} | - | - | {} | - | {} | - | {} / {} | {} |",
                row.entries,
                mib(row.archive_bytes),
                kib(row.directory_bytes),
                label,
                seek.page_serial,
                seek.has_read_guard,
                kib(seek.target.member_span),
                kib(seek.target.member_span + row.directory_bytes + SLACK_BYTES),
                ms1(seek.total_wall()),
                ms1(seek.total_wall()),
                if seek.content_ok { "pass" } else { "FAIL" },
            );
        }

        // 5. Modeled Link baseline on the exact same archive and targets.
        let rep = row
            .modeled
            .iter()
            .max_by_key(|seek| seek.bytes())
            .expect("at least one modeled seek per lane");
        let link_times: Vec<_> = row.modeled.iter().map(Seek::link_time).collect();
        let total_times: Vec<_> = row.modeled.iter().map(Seek::first_preview).collect();
        let max_total = rep.bytes();
        let ratio = max_total as f64 / rep.target.member_span.max(1) as f64;
        let allowance = rep.target.member_span + row.directory_bytes + SLACK_BYTES;
        let gate = if percentile(&total_times, 95) <= FIRST_PREVIEW_P95 {
            "pass"
        } else {
            "over 1.5 s"
        };
        let _ = writeln!(
            out,
            "| {} | {} | {} | modeled Link | {} | Sequential | true | true | {}/{}/{} | {}/{}/{}/{} | {} | {:.2}x | {} | {} / {} | {} / {} | {} |",
            row.entries,
            mib(row.archive_bytes),
            kib(row.directory_bytes),
            row.modeled.len(),
            rep.open.reads,
            rep.directory.reads,
            rep.member.reads,
            kib(rep.open.bytes),
            kib(rep.directory.bytes),
            kib(rep.member.bytes),
            kib(max_total),
            kib(rep.target.member_span),
            ratio,
            kib(allowance),
            ms1(percentile(&link_times, 50)),
            ms1(percentile(&link_times, 95)),
            ms1(percentile(&total_times, 50)),
            ms1(percentile(&total_times, 95)),
            gate,
        );
    }

    // Phase wall-clock breakdown (read_at vs non-read_at metadata/open/CPU) for first-touch cold.
    out.push_str("\n### First-touch cold phase breakdown (`read_at ms + other ms`)\n\n");
    out.push_str(
        "| entries | open (`read_at + other`) | directory (`read_at + other`) | member (`read_at + other`) | medium.open ms | total read_at ms | total other ms | total ms |\n",
    );
    out.push_str("| --- | --- | --- | --- | ---: | ---: | ---: | ---: |\n");
    for row in &report.rows {
        let s = row.first_touch_cold;
        let total_other = s.open.other_wall() + s.directory.other_wall() + s.member.other_wall();
        let _ = writeln!(
            out,
            "| {} | {} + {} | {} + {} | {} + {} | {} | {} | {} | {} |",
            row.entries,
            ms1(s.open.read_wall),
            ms1(s.open.other_wall()),
            ms1(s.directory.read_wall),
            ms1(s.directory.other_wall()),
            ms1(s.member.read_wall),
            ms1(s.member.other_wall()),
            ms1(s.medium_open_wall),
            ms1(s.total_read_wall()),
            ms1(total_other),
            ms1(s.total_wall()),
        );
    }

    // ABBA instrumentation-overhead control table.
    out.push_str(
        "\n### Instrumentation overhead control (ABBA U/M/M/U, same target in fresh archives)\n\nThe p50 uses nearest rank, which selects the lower of two observations.\n\n",
    );
    out.push_str(
        "| path | entries | n | serial | guard | cold open ms (p50) | cold total ms (p50) | warm total ms (p50) | medium.open ms (p50) |\n",
    );
    out.push_str("| --- | ---: | ---: | --- | --- | ---: | ---: | ---: | ---: |\n");
    let u_open: Vec<_> = report
        .abba
        .uninstrumented
        .iter()
        .map(|(c, _)| c.open_wall)
        .collect();
    let u_cold: Vec<_> = report
        .abba
        .uninstrumented
        .iter()
        .map(|(c, _)| c.total_wall())
        .collect();
    let u_warm: Vec<_> = report
        .abba
        .uninstrumented
        .iter()
        .map(|(_, w)| w.total_wall())
        .collect();
    let u_serial = report
        .abba
        .uninstrumented
        .iter()
        .all(|(c, _)| c.page_serial);
    let u_guard = report
        .abba
        .uninstrumented
        .iter()
        .all(|(c, _)| c.has_read_guard);
    let _ = writeln!(
        out,
        "| uninstrumented (`ZipOptions::default()`) | {} | {} | {} | {} | {} | {} | {} | - |",
        report.abba.entries,
        report.abba.uninstrumented.len(),
        u_serial,
        u_guard,
        ms1(percentile(&u_open, 50)),
        ms1(percentile(&u_cold, 50)),
        ms1(percentile(&u_warm, 50)),
    );
    let m_open: Vec<_> = report
        .abba
        .metered
        .iter()
        .map(|(c, _)| c.open.wall)
        .collect();
    let m_cold: Vec<_> = report
        .abba
        .metered
        .iter()
        .map(|(c, _)| c.total_wall())
        .collect();
    let m_warm: Vec<_> = report
        .abba
        .metered
        .iter()
        .map(|(_, w)| w.total_wall())
        .collect();
    let m_med: Vec<_> = report
        .abba
        .metered
        .iter()
        .map(|(c, _)| c.medium_open_wall)
        .collect();
    let m_serial = report.abba.metered.iter().all(|(c, _)| c.page_serial);
    let m_guard = report.abba.metered.iter().all(|(c, _)| c.has_read_guard);
    let _ = writeln!(
        out,
        "| metered (`Medium` + `TimedSource`) | {} | {} | {} | {} | {} | {} | {} | {} |",
        report.abba.entries,
        report.abba.metered.len(),
        m_serial,
        m_guard,
        ms1(percentile(&m_open, 50)),
        ms1(percentile(&m_cold, 50)),
        ms1(percentile(&m_warm, 50)),
        ms1(percentile(&m_med, 50)),
    );

    // Native mount cancellation controls table.
    out.push_str("\n### Native mount cancellation controls\n\n");
    out.push_str(
        "| control | seek class | serial | outcome | ack / decode ms | member reads | member read / payload KiB |\n",
    );
    out.push_str("| --- | --- | --- | --- | ---: | ---: | ---: |\n");
    let c = report.cancels;
    let sc = seek_class_label(c.seek_class);
    let _ = writeln!(
        out,
        "| pre-cancelled before decode | {sc} | {} | {} |",
        c.page_serial,
        format_cancel_outcome(c.pre_cancel, c.member_span),
    );
    let _ = writeln!(
        out,
        "| chunk-boundary (after 1st member read) | {sc} | {} | {} |",
        c.page_serial,
        format_cancel_outcome(c.chunk_boundary, c.member_span),
    );
    let _ = writeln!(
        out,
        "| wall-clock timer ({} ms from first member read entry) | {sc} | {} | {} |",
        c.cancel_after.as_millis(),
        c.page_serial,
        format_cancel_outcome(c.in_flight, c.member_span),
    );
    if let Some(position) = c.timer_read_position {
        let timing = match position {
            TimerReadPosition::Inside => "inside the first inner read span",
            TimerReadPosition::Outside => "outside the first inner read span",
            TimerReadPosition::Indeterminate => {
                "within a timestamp interval overlapping the first inner read's boundary"
            }
        };
        let _ = writeln!(
            out,
            "\nThe timed flag was published {timing}. The acknowledged time is an upper bound."
        );
    }

    out
}

fn write_native_summary_row(out: &mut String, row: &MountRow, lane: &str, samples: &[NativeSeek]) {
    let rep = samples
        .iter()
        .max_by_key(|seek| seek.total_bytes())
        .expect("at least one metered seek per lane");
    let read_walls: Vec<_> = samples.iter().map(NativeSeek::total_read_wall).collect();
    let total_walls: Vec<_> = samples.iter().map(NativeSeek::total_wall).collect();
    let max_total = rep.total_bytes();
    let ratio = max_total as f64 / rep.target.member_span.max(1) as f64;
    let allowance = rep.byte_allowance(row.directory_bytes);
    let all_ok = samples.iter().all(|s| s.content_ok);
    let all_serial = samples.iter().all(|s| s.page_serial);
    let all_guard = samples.iter().all(|s| s.has_read_guard);
    let _ = writeln!(
        out,
        "| {} | {} | {} | {} | {} | {} | {} | {} | {}/{}/{} | {}/{}/{}/{} | {} | {:.2}x | {} | {} / {} | {} / {} | {} |",
        row.entries,
        mib(row.archive_bytes),
        kib(row.directory_bytes),
        lane,
        samples.len(),
        seek_class_label(rep.seek_class),
        all_serial,
        all_guard,
        rep.open.reads,
        rep.directory.reads,
        rep.member.reads,
        kib(rep.open.bytes),
        kib(rep.directory.bytes),
        kib(rep.member.bytes),
        kib(max_total),
        kib(rep.target.member_span),
        ratio,
        kib(allowance),
        ms1(percentile(&read_walls, 50)),
        ms1(percentile(&read_walls, 95)),
        ms1(percentile(&total_walls, 50)),
        ms1(percentile(&total_walls, 95)),
        if all_ok { "pass" } else { "FAIL" },
    );
}

/// Runs the native mount measurements and renders the Markdown report.
///
/// # Errors
///
/// Any configuration, I/O, verification, or cleanup failure.
pub fn run_report(config: &MountConfig) -> Result<String, String> {
    let report = run_measurements(config)?;
    Ok(render_report(&report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn mount_config_parses_defaults_overrides_and_rejects_invalid_inputs() {
        let parsed = MountConfig::parse(args(&["--source", "/data", "--mount", "/share"])).unwrap();
        assert_eq!(parsed.source, PathBuf::from("/data"));
        assert_eq!(parsed.mount, PathBuf::from("/share"));
        assert_eq!(parsed.entries, [10_000, 100_000, 1_000_000]);
        assert_eq!((parsed.samples, parsed.edge), (12, 1024));
        assert_eq!(parsed.max_archive_bytes, 250 << 20);
        assert_eq!(parsed.cancel_after, Duration::from_millis(15));
        assert_eq!(parsed.compare_profile, LinkProfile::SHARE_40MS_20MIB);

        let custom = MountConfig::parse(args(&[
            "--source",
            "/src",
            "--mount",
            "/mnt",
            "--entries",
            "500,2000",
            "--samples",
            "4",
            "--edge",
            "256",
            "--max-archive-mib",
            "64",
            "--cancel-after-ms",
            "0",
            "--link-rtt-ms",
            "0",
            "--link-mib-s",
            "100",
        ]))
        .unwrap();
        assert_eq!(custom.entries, [500, 2000]);
        assert_eq!(custom.max_archive_bytes, 64 << 20);
        assert_eq!(custom.cancel_after, Duration::ZERO);
        assert_eq!(custom.compare_profile.rtt, Duration::ZERO);
        assert_eq!(custom.compare_profile.bytes_per_second, 100 << 20);

        for bad in [
            vec!["--mount", "/share"],
            vec!["--source", "/data"],
            vec!["--source", "/data", "--mount", "/share", "--bogus", "1"],
            vec!["--source", "/data", "--mount"],
            vec!["--source", "/data", "--mount", "/share", "--entries", "1"],
            vec!["--source", "/data", "--mount", "/share", "--samples", "0"],
            vec!["--source", "/data", "--mount", "/share", "--edge", "0"],
            vec![
                "--source",
                "/data",
                "--mount",
                "/share",
                "--max-archive-mib",
                "0",
            ],
            vec![
                "--source",
                "/data",
                "--mount",
                "/share",
                "--max-archive-mib",
                "251",
            ],
            vec![
                "--source",
                "/data",
                "--mount",
                "/share",
                "--link-mib-s",
                "0",
            ],
            vec![
                "--source",
                "/data",
                "--mount",
                "/share",
                "--link-mib-s",
                "17592186044416",
            ],
            vec![
                "--source",
                "/data",
                "--mount",
                "/share",
                "--entries",
                "nope",
            ],
        ] {
            assert!(MountConfig::parse(args(&bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn size_estimator_accepts_default_million_entry_archive_under_250_mib() {
        let est = estimate_archive_bytes(1_000_000, 12, 1024).unwrap();
        assert!(est <= 250 << 20, "estimate {est} exceeds 250 MiB");
        assert!(est > 180 << 20, "estimate {est} unexpectedly small");
        assert!(estimate_archive_bytes(usize::MAX, 1, 1024).is_err());
    }

    #[test]
    fn oversize_target_request_is_rejected_before_sampling_or_writing() {
        let dir = tempfile::tempdir().unwrap();
        let result = build_bounded_archive(
            dir.path(),
            "oversize.zip",
            1_000_000,
            1_000_000,
            7,
            1024,
            250 * BYTES_PER_MIB,
        );
        assert!(
            matches!(result, Err(error) if error.contains("750000 targets") && error.contains("exceeds cap"))
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn non_monotonic_order_alternates_from_back_and_front_without_duplicates() {
        assert_eq!(non_monotonic_order(0), Vec::<usize>::new());
        assert_eq!(non_monotonic_order(1), vec![0]);
        assert_eq!(non_monotonic_order(5), vec![4, 0, 3, 1, 2]);
        assert_eq!(non_monotonic_order(6), vec![5, 0, 4, 1, 3, 2]);
    }

    #[test]
    fn fs_type_names_and_mountinfo_allowlist_cover_expected_filesystems() {
        for (magic, expected) in [
            (0xFE53_4D42, "smb2"),
            (0xFF53_4D42, "cifs"),
            (0x517B, "smb"),
            (0x6969, "nfs"),
            (0x6573_5546, "fuse"),
            (0x0102_1997, "9p"),
            (0x00C3_6400, "ceph"),
            (0x5346_414F, "afs"),
            (0x0102_1994, "tmpfs"),
            (0x8584_58F6, "ramfs"),
            (0xEF53, "ext4"),
            (0x5846_5342, "xfs"),
            (0x9123_683E, "btrfs"),
            (0x794C_7630, "overlayfs"),
            (0xDEAD_BEEF, "unknown"),
        ] {
            assert_eq!(fs_type_name(magic), expected);
        }

        // All four (mount_opts, super_opts) ro/rw permutations, including per-mount
        // `ro` over an `rw` superblock (as observed on read-only Linux CIFS mounts).
        for (m_flag, s_flag, expected_mode) in [
            ("ro", "ro", "ro"),
            ("ro", "rw", "ro"),
            ("rw", "ro", "ro"),
            ("rw", "rw", "rw"),
        ] {
            let line = format!(
                "22 1 0:42 / /share {m_flag},relatime - cifs //192.0.2.2/secret {s_flag},vers=3.1.1,cache=none,username=alice,addr=192.0.2.2,rsize=4194304,wsize=4194304,actimeo=0,serverino\n"
            );
            let opts = parse_mountinfo_options(&line, Some(22), 0, 42, None);
            assert_eq!(
                opts,
                vec![
                    expected_mode,
                    "vers=3.1.1",
                    "cache=none",
                    "rsize=4194304",
                    "wsize=4194304",
                    "actimeo=0",
                    "serverino",
                ],
                "mount={m_flag}, super={s_flag}"
            );
            assert!(
                !(opts.iter().any(|o| o == "ro") && opts.iter().any(|o| o == "rw")),
                "ro and rw must never appear together: {opts:?}"
            );
            assert!(
                !opts.iter().any(|o| o.contains("alice")
                    || o.contains("secret")
                    || o.contains("192.0.2.2"))
            );
        }

        // Two different mount IDs sharing one device (`0:42`): mount 22 is rw,
        // mount 23 is an ro bind mount on the same rw superblock.
        let multi = "\
22 1 0:42 / /mnt/rw rw,relatime - cifs //192.0.2.2/fixture rw,vers=3.1.1,cache=none,serverino\n\
23 1 0:42 / /share ro,nosuid,relatime - cifs //192.0.2.2/fixture rw,vers=3.1.1,cache=none,serverino\n";
        let rw_opts = parse_mountinfo_options(multi, Some(22), 0, 42, Some(false));
        assert_eq!(rw_opts, vec!["rw", "vers=3.1.1", "cache=none", "serverino"]);
        let ro_opts = parse_mountinfo_options(multi, Some(23), 0, 42, Some(true));
        assert_eq!(ro_opts, vec!["ro", "vers=3.1.1", "cache=none", "serverino"]);
        // Without mount_id, conflicting mount IDs on one device defer ro/rw to fstatfs.
        let fallback_ro = parse_mountinfo_options(multi, None, 0, 42, Some(true));
        assert_eq!(
            fallback_ro,
            vec!["ro", "vers=3.1.1", "cache=none", "serverino"]
        );
        let fallback_ambiguous = parse_mountinfo_options(multi, None, 0, 42, None);
        assert_eq!(
            fallback_ambiguous,
            vec!["vers=3.1.1", "cache=none", "serverino"]
        );
        // Unmatched device still preserves fstatfs rdonly if known, else empty.
        assert_eq!(
            parse_mountinfo_options(multi, None, 99, 99, Some(true)),
            vec!["ro"]
        );
        assert_eq!(
            parse_mountinfo_options(multi, None, 99, 99, Some(false)),
            vec!["rw"]
        );
        assert!(parse_mountinfo_options(multi, None, 99, 99, None).is_empty());
        assert_eq!(
            parse_mountinfo_options("", Some(30), 0, 77, Some(true)),
            ["ro"]
        );

        // Check the live mount ID when the running kernel supplies it.
        #[cfg(target_os = "linux")]
        {
            let dir = tempfile::tempdir().unwrap();
            if let Ok(stx) = rustix::fs::statx(
                rustix::fs::CWD,
                dir.path(),
                rustix::fs::AtFlags::empty(),
                rustix::fs::StatxFlags::MNT_ID,
            ) && stx.stx_mask & rustix::fs::StatxFlags::MNT_ID.bits() != 0
            {
                assert!(stx.stx_mnt_id > 0);
            }
        }
    }

    #[test]
    fn share_classification_requires_sequential_serial_and_guarded() {
        let remote = SeekClass::Sequential;
        assert!(verify_classification(remote, Some(remote), true, true).is_ok());
        assert!(verify_classification(remote, Some(SeekClass::Random), false, false).is_err());
        assert!(verify_classification(remote, Some(remote), false, true).is_err());
        assert!(verify_classification(remote, None, true, false).is_err());
    }

    #[test]
    fn eviction_labels_and_phase_other_wall_are_consistent() {
        assert_eq!(Eviction::FirstTouch.label(), "first-touch cold");
        assert_eq!(
            Eviction::FadviseRequested.label(),
            "fadvise DONTNEED (unverified)"
        );
        assert_eq!(Eviction::NotEvicted.label(), "not evicted");
        assert_eq!(Eviction::WarmReread.label(), "warm reread");
        let phase = NativePhase {
            bytes: 4096,
            reads: 2,
            read_wall: Duration::from_millis(3),
            wall: Duration::from_millis(10),
        };
        assert_eq!(phase.other_wall(), Duration::from_millis(7));
    }

    #[test]
    fn end_to_end_local_mount_check_runs_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let config = MountConfig {
            source: dir.path().to_owned(),
            mount: dir.path().to_owned(),
            entries: vec![200],
            samples: 3,
            edge: 64,
            max_archive_bytes: 16 << 20,
            cancel_after: Duration::from_millis(50),
            compare_profile: LinkProfile::SHARE_40MS_20MIB,
        };
        let report = run_measurements(&config).unwrap();
        assert!(report.env.same_canonical_dir);
        assert_eq!(report.rows.len(), 1);
        let row = &report.rows[0];
        assert_eq!(row.entries, 200);
        assert_eq!(row.first_touch_cold.eviction, Eviction::FirstTouch);
        assert_eq!(row.first_touch_warm.eviction, Eviction::WarmReread);
        assert_eq!(row.first_touch_cold.seek_class, SeekClass::Random);
        assert!(!row.first_touch_cold.page_serial);
        assert!(!row.first_touch_cold.has_read_guard);
        assert_eq!(row.subsequent_cold.len(), 2);
        assert_eq!(row.subsequent_warm.len(), 2);
        assert!(row.first_touch_cold.content_ok);
        assert!(row.uninstrumented_cold.content_ok);
        assert_eq!(report.abba.uninstrumented.len(), 2);
        assert_eq!(report.abba.metered.len(), 2);
        let probe_target = report.abba.uninstrumented[0].0.target;
        assert!(
            report
                .abba
                .uninstrumented
                .iter()
                .all(|(cold, warm)| { cold.target == probe_target && warm.target == probe_target })
        );
        assert!(
            report
                .abba
                .metered
                .iter()
                .all(|(cold, warm)| { cold.target == probe_target && warm.target == probe_target })
        );
        assert!(matches!(
            report.cancels.pre_cancel,
            CancelOutcome::Acknowledged {
                member_reads: 0,
                ..
            }
        ));
        assert!(matches!(
            report.cancels.chunk_boundary,
            CancelOutcome::Acknowledged { .. }
        ));
        let md = render_report(&report);
        assert!(
            md.contains("## Native mount distant-seek verification"),
            "{md}"
        );
        assert!(md.contains("| first-touch cold |"), "{md}");
        assert!(md.contains("| warm reread |"), "{md}");
        assert!(md.contains("| modeled Link |"), "{md}");
        assert!(md.contains("### Instrumentation overhead control"), "{md}");
        assert!(
            md.contains("### Native mount cancellation controls"),
            "{md}"
        );
        // Scratch directory must be completely clean after run.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let mut report = report;
        let row = &mut report.rows[0];
        let native = row.first_touch_warm;
        let modeled = row.modeled[0];
        row.subsequent_warm = vec![NativeSeek {
            directory: NativePhase {
                bytes: native.directory.bytes + 1024,
                wall: native.directory.wall + Duration::from_millis(1),
                ..native.directory
            },
            ..native
        }];
        row.modeled = vec![
            modeled,
            Seek {
                directory: crate::measure::Phase {
                    bytes: modeled.directory.bytes + 1024,
                    ..modeled.directory
                },
                ..modeled
            },
        ];
        let md = render_report(&report);
        for (lane, open, directory, member) in [
            (
                "warm reread",
                native.open.bytes,
                native.directory.bytes + 1024,
                native.member.bytes,
            ),
            (
                "modeled Link",
                modeled.open.bytes,
                modeled.directory.bytes + 1024,
                modeled.member.bytes,
            ),
        ] {
            let expected_bytes = format!(
                "| {}/{}/{}/{} |",
                kib(open),
                kib(directory),
                kib(member),
                kib(open + directory + member)
            );
            let row = md
                .lines()
                .find(|line| line.contains(&format!("| {lane} |")))
                .unwrap();
            assert!(row.contains(&expected_bytes), "{row}");
        }
    }

    #[test]
    fn missing_mount_mapping_and_cap_violations_fail_clearly() {
        let src = tempfile::tempdir().unwrap();
        let unrelated_mnt = tempfile::tempdir().unwrap();
        let bad_map = MountConfig {
            source: src.path().to_owned(),
            mount: unrelated_mnt.path().to_owned(),
            entries: vec![40],
            samples: 1,
            edge: 16,
            max_archive_bytes: 16 << 20,
            cancel_after: Duration::ZERO,
            compare_profile: LinkProfile::SHARE_40MS_20MIB,
        };
        let err = run_measurements(&bad_map).unwrap_err();
        assert!(err.contains("did not expose"), "{err}");
        assert_eq!(std::fs::read_dir(src.path()).unwrap().count(), 0);

        let tiny_cap = MountConfig {
            source: src.path().to_owned(),
            mount: src.path().to_owned(),
            entries: vec![10_000],
            samples: 2,
            edge: 1024,
            max_archive_bytes: 1 << 20,
            cancel_after: Duration::ZERO,
            compare_profile: LinkProfile::SHARE_40MS_20MIB,
        };
        let cap_err = run_measurements(&tiny_cap).unwrap_err();
        assert!(cap_err.contains("exceeds cap"), "{cap_err}");
    }

    #[test]
    fn verify_decoded_detects_length_name_edge_and_pixel_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let spec = ArchiveSpec::png(40, vec![10, 20], 32);
        let archive = build(&dir.path().join("v.zip"), &spec).unwrap();
        let p0 = decode_reference(&archive, archive.targets[0]).unwrap();
        let p1 = decode_reference(&archive, archive.targets[1]).unwrap();
        let name = archive.member_name(archive.targets[0]);

        verify_decoded(
            archive.len,
            archive.len,
            &name,
            &name,
            32,
            &p0,
            Some(&p0),
            &p0,
        )
        .unwrap();
        assert!(
            verify_decoded(
                archive.len,
                archive.len + 1,
                &name,
                &name,
                32,
                &p0,
                None,
                &p0
            )
            .unwrap_err()
            .contains("length mismatch")
        );
        assert!(
            verify_decoded(
                archive.len,
                archive.len,
                &name,
                "wrong.png",
                32,
                &p0,
                None,
                &p0
            )
            .unwrap_err()
            .contains("name mismatch")
        );
        assert!(
            verify_decoded(archive.len, archive.len, &name, &name, 64, &p0, None, &p0)
                .unwrap_err()
                .contains("edge mismatch")
        );
        assert!(
            verify_decoded(
                archive.len,
                archive.len,
                &name,
                &name,
                32,
                &p0,
                Some(&p1),
                &p0
            )
            .unwrap_err()
            .contains("warm reread")
        );
        assert!(
            verify_decoded(archive.len, archive.len, &name, &name, 32, &p0, None, &p1)
                .unwrap_err()
                .contains("diverged from local")
        );
    }

    #[test]
    fn timer_window_marks_a_publication_bracket_across_either_read_boundary() {
        let now = Instant::now();
        let time = |ms| now + Duration::from_millis(ms);
        let mut timing = TimerState {
            first_read: Some((time(5), time(15))),
            ..TimerState::default()
        };
        assert_eq!(timing.publication_position(), None);
        for (before, after, expected) in [
            (2, 4, TimerReadPosition::Outside),
            (4, 6, TimerReadPosition::Indeterminate),
            (8, 12, TimerReadPosition::Inside),
            (12, 16, TimerReadPosition::Indeterminate),
            (16, 17, TimerReadPosition::Outside),
        ] {
            timing.publication = Some((time(before), time(after)));
            assert_eq!(timing.publication_position(), Some(expected));
        }
    }

    #[test]
    fn timed_source_records_publication_inside_the_first_read() {
        use std::sync::mpsc;

        struct HeldRead {
            signal: Arc<(Mutex<TimerState>, Condvar)>,
            entered: mpsc::Sender<()>,
        }
        impl ByteSource for HeldRead {
            fn len(&self) -> Option<u64> {
                Some(1)
            }
            fn read_at(&self, _offset: u64, buf: &mut [u8]) -> io::Result<usize> {
                let (lock, published) = &*self.signal;
                let state = lock.lock().unwrap();
                self.entered.send(()).unwrap();
                let (state, _) = published
                    .wait_timeout_while(state, Duration::from_secs(5), |s| s.publication.is_none())
                    .unwrap();
                assert!(state.publication.is_some(), "the timer worker published");
                buf[0] = 1;
                Ok(1)
            }
        }

        let (entered, read_entered) = mpsc::channel();
        let signal = Arc::new((Mutex::new(TimerState::default()), Condvar::new()));
        let cancelled = AtomicBool::new(false);
        let source = TimedSource::new(
            HeldRead {
                signal: Arc::clone(&signal),
                entered,
            },
            CancelHook::NotifyOnFirstRead {
                armed: Arc::new(AtomicBool::new(true)),
                signal: Arc::clone(&signal),
            },
        );
        std::thread::scope(|scope| {
            let worker_signal = signal.as_ref();
            let worker_cancelled = &cancelled;
            scope.spawn(move || {
                read_entered.recv_timeout(Duration::from_secs(5)).unwrap();
                InFlightTimer::wait_and_publish(worker_signal, Duration::ZERO, worker_cancelled);
                worker_signal.1.notify_one();
            });
            assert_eq!(source.read_at(0, &mut [0]).unwrap(), 1);
        });
        assert!(cancelled.load(Ordering::Acquire));
        assert_eq!(
            signal.0.lock().unwrap().publication_position(),
            Some(TimerReadPosition::Inside)
        );
    }

    #[test]
    fn sequential_source_checks_chunk_cancellation_and_timer_modes() {
        let dir = tempfile::tempdir().unwrap();
        // A 1024px PNG spans multiple member reads. The timer can run after any
        // of those reads or the decode can finish before it runs.
        let controls = run_cancel_controls_with(
            dir.path(),
            dir.path(),
            40,
            1024,
            16 << 20,
            Duration::from_millis(5),
            |path| {
                Ok(Arc::new(lt_source::ShapedSource::new(
                    FileSource::open(path)?,
                    lt_source::Link::new(LinkProfile::LOCAL),
                )) as Arc<dyn ByteSource>)
            },
        )
        .unwrap();
        assert_eq!(controls.seek_class, SeekClass::Sequential);
        assert!(controls.page_serial);
        match controls.chunk_boundary {
            CancelOutcome::Acknowledged {
                member_reads,
                member_bytes,
                ..
            } => {
                assert_eq!(member_reads, 1);
                assert!(member_bytes < controls.member_span);
            }
            other => panic!("expected chunk cancel acknowledgement, got {other:?}"),
        }
        assert_ne!(controls.in_flight, CancelOutcome::Disabled);
        let disabled = run_cancel_controls_with(
            dir.path(),
            dir.path(),
            40,
            64,
            16 << 20,
            Duration::ZERO,
            |path| Ok(Arc::new(FileSource::open(path)?) as Arc<dyn ByteSource>),
        )
        .unwrap();
        assert_eq!(disabled.in_flight, CancelOutcome::Disabled);
        assert_eq!(
            format_cancel_outcome(CancelOutcome::Disabled, 1024),
            "disabled | - | - | -"
        );
    }
}
