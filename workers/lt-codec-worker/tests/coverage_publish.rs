//! Controlled coverage-build proof that a confined worker killed mid-write
//! never publishes a partial `.profraw`, while healthy sibling workers still
//! publish valid profiles that merge and contribute coverage.

#[cfg(not(all(target_os = "linux", coverage)))]
fn main() {}

#[cfg(all(target_os = "linux", coverage))]
fn main() {
    if let Ok(mode) = std::env::var("LT_COVERAGE_TEST_MODE") {
        child::run(&mode);
        return;
    }
    const TEST_NAME: &str = "killed_worker_during_profile_write_never_publishes_a_partial_profile";
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ignored = args.iter().any(|arg| arg == "--ignored");
    if args.iter().any(|arg| arg == "--list") {
        if !ignored {
            println!("{TEST_NAME}: test");
        }
        return;
    }
    if ignored {
        return;
    }
    let exact = args.iter().any(|arg| arg == "--exact");
    let matches_pattern = |pattern: &str| {
        if exact {
            pattern == TEST_NAME
        } else {
            TEST_NAME.contains(pattern)
        }
    };
    let mut filters = Vec::new();
    let mut skipped = false;
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        if arg == "--skip" {
            if let Some(pattern) = iter.next() {
                skipped |= matches_pattern(pattern);
            }
        } else if let Some(pattern) = arg.strip_prefix("--skip=") {
            skipped |= matches_pattern(pattern);
        } else if matches!(
            arg,
            "--format" | "--color" | "--logfile" | "--test-threads" | "--shuffle-seed" | "-Z"
        ) {
            let _ = iter.next();
        } else if !arg.starts_with('-') {
            filters.push(arg);
        }
    }
    if skipped || (!filters.is_empty() && !filters.into_iter().any(matches_pattern)) {
        return;
    }
    parent::run();
}

#[cfg(all(target_os = "linux", coverage))]
mod child {
    use std::sync::atomic::{AtomicI32, Ordering};

    static MARKER_FD: AtomicI32 = AtomicI32::new(-1);
    static HOLD_FD: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn sigxfsz_marker_handler(_sig: libc::c_int) {
        let byte = b'W';
        // SAFETY: `write` and `read` are async-signal-safe on the inherited Unix socket fds.
        unsafe {
            let _ = libc::write(
                MARKER_FD.load(Ordering::Relaxed),
                (&raw const byte).cast(),
                1,
            );
            let mut buf = 0_u8;
            let hold = HOLD_FD.load(Ordering::Relaxed);
            while libc::read(hold, (&raw mut buf).cast(), 1) < 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
            {}
        }
    }

    #[inline(never)]
    fn coverage_publish_marker() -> u32 {
        std::hint::black_box(0x294_u32)
    }

    #[inline(never)]
    fn coverage_publish_unreached_marker() -> u32 {
        std::hint::black_box(0x295_u32)
    }

    pub(super) fn run(mode: &str) {
        if mode != "clean" {
            let limit = libc::rlimit {
                rlim_cur: 4096,
                rlim_max: 4096,
            };
            // SAFETY: valid `rlimit` input for `RLIMIT_FSIZE`.
            assert_eq!(
                unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &raw const limit) },
                0
            );
            // SAFETY: zeroed Linux `sigaction` has empty mask and no flags.
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            if mode == "kill" {
                MARKER_FD.store(
                    std::env::var("LT_MARKER_FD").unwrap().parse().unwrap(),
                    Ordering::Relaxed,
                );
                HOLD_FD.store(
                    std::env::var("LT_HOLD_FD").unwrap().parse().unwrap(),
                    Ordering::Relaxed,
                );
                action.sa_sigaction = sigxfsz_marker_handler as *const () as usize;
            } else {
                action.sa_sigaction = libc::SIG_IGN;
            }
            // SAFETY: `action` is valid for `SIGXFSZ`.
            assert_eq!(
                unsafe { libc::sigaction(libc::SIGXFSZ, &raw const action, std::ptr::null_mut()) },
                0
            );
        }
        let confinement = lt_codec_worker::confine().report;
        assert!(
            confinement.no_new_privs && confinement.seccomp && confinement.landlock_abi >= 1,
            "{confinement:?}"
        );
        if mode == "clean" {
            std::hint::black_box(coverage_publish_unreached_marker as fn() -> u32);
            assert_eq!(coverage_publish_marker(), 0x294);
        }
    }
}

#[cfg(all(target_os = "linux", coverage))]
mod parent {
    use std::io::Read as _;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::net::UnixStream;
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::time::Duration;

    fn llvm_profdata() -> PathBuf {
        if let Some(path) = std::env::var_os("LLVM_PROFDATA") {
            return PathBuf::from(path);
        }
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        if let Ok(output) = Command::new(rustc)
            .args(["--print", "target-libdir"])
            .output()
            && output.status.success()
        {
            let libdir = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            let candidate = libdir.join("../bin/llvm-profdata");
            if candidate.is_file() {
                return candidate;
            }
        }
        PathBuf::from("llvm-profdata")
    }

    fn files_with_suffix(dir: &Path, suffix: &str) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                path.file_name()?
                    .to_string_lossy()
                    .ends_with(suffix)
                    .then_some(path)
            })
            .collect();
        found.sort();
        found
    }

    fn run_profdata(args: &[&std::ffi::OsStr]) -> Output {
        Command::new(llvm_profdata())
            .args(args)
            .output()
            .expect("llvm-profdata runs")
    }

    /// Parses the numeric `Function count:` for the single function record
    /// whose header line contains `symbol`, stopping at the next record.
    /// Returns `Err` if multiple records match or the count cannot be parsed.
    fn function_count(report: &str, symbol: &str) -> Result<Option<u64>, &'static str> {
        let mut in_record = false;
        let mut matched = None;
        for line in report.lines() {
            if let Some(header) = line.strip_prefix("  ")
                && !header.starts_with(' ')
                && header.ends_with(':')
            {
                in_record = header.contains(symbol);
                continue;
            }
            if in_record && let Some(count) = line.trim().strip_prefix("Function count:") {
                let value = count
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| "invalid Function count")?;
                if matched.replace(value).is_some() {
                    return Err("ambiguous duplicate function record");
                }
            }
        }
        Ok(matched)
    }

    pub(super) fn run() {
        // Pin the parser against missing records, zero counts, duplicates, and
        // trailing records with positive counts so a match never bleeds across.
        let sample = concat!(
            "  _RNv_target_zero:\n",
            "    Hash: 0x1\n",
            "    Counters: 1\n",
            "    Function count: 0\n",
            "    Block counts: []\n",
            "  _RNv_other_positive:\n",
            "    Hash: 0x2\n",
            "    Counters: 1\n",
            "    Function count: 7\n",
            "    Block counts: [1]\n",
        );
        assert_eq!(function_count(sample, "target_zero"), Ok(Some(0)));
        assert_eq!(function_count(sample, "other_positive"), Ok(Some(7)));
        assert_eq!(function_count(sample, "missing_symbol"), Ok(None));
        assert!(function_count(sample, "_RNv_").is_err());

        let exe = std::env::current_exe().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let pattern = dir.path().join("fixture-%p-%10m.profraw");

        // Case A: kill an instrumented confined worker precisely mid-write.
        let (mut marker_parent, marker_child) = UnixStream::pair().unwrap();
        let (_hold_parent, hold_child) = UnixStream::pair().unwrap();
        marker_parent
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let marker_fd = marker_child.as_raw_fd();
        let hold_fd = hold_child.as_raw_fd();
        let mut cmd = Command::new(&exe);
        cmd.env("LLVM_PROFILE_FILE", &pattern)
            .env("LT_COVERAGE_TEST_MODE", "kill")
            .env("LT_MARKER_FD", marker_fd.to_string())
            .env("LT_HOLD_FD", hold_fd.to_string());
        // SAFETY: `marker_child` and `hold_child` remain open through spawn;
        // `fcntl` is async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                for fd in [marker_fd, hold_fd] {
                    if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().unwrap();
        drop(marker_child);
        drop(hold_child);

        let mut marker = [0_u8; 1];
        marker_parent
            .read_exact(&mut marker)
            .expect("child reached mid-write SIGXFSZ marker");
        assert_eq!(&marker, b"W");
        child.kill().unwrap();
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));

        assert!(
            files_with_suffix(dir.path(), ".profraw").is_empty(),
            "killed worker must never publish a partial .profraw"
        );
        let parts = files_with_suffix(dir.path(), ".profraw.part");
        assert_eq!(
            parts.len(),
            1,
            "expected one staged .profraw.part: {parts:?}"
        );
        assert_eq!(std::fs::metadata(&parts[0]).unwrap().len(), 4096);

        // Prove the captured truncated file genuinely fails llvm-profdata merge
        // if it had been exposed under a `.profraw` name (the #294 failure).
        let corrupt_dir = tempfile::tempdir().unwrap();
        let corrupt_copy = corrupt_dir.path().join("corrupt.profraw");
        let corrupt_out = corrupt_dir.path().join("corrupt.profdata");
        std::fs::copy(&parts[0], &corrupt_copy).unwrap();
        let corrupt_merge = run_profdata(&[
            "merge".as_ref(),
            "-sparse".as_ref(),
            corrupt_copy.as_os_str(),
            "-o".as_ref(),
            corrupt_out.as_os_str(),
        ]);
        assert!(
            !corrupt_merge.status.success(),
            "truncated 4096-byte profile should fail llvm-profdata merge"
        );

        // Case B: a healthy sibling worker in the same directory still publishes
        // a valid `.profraw` that merges cleanly and contributes coverage.
        let clean = Command::new(&exe)
            .env("LLVM_PROFILE_FILE", &pattern)
            .env("LT_COVERAGE_TEST_MODE", "clean")
            .status()
            .unwrap();
        assert!(clean.success(), "{clean:?}");

        let profraws = files_with_suffix(dir.path(), ".profraw");
        assert_eq!(
            profraws.len(),
            1,
            "expected one valid .profraw: {profraws:?}"
        );
        assert!(std::fs::metadata(&profraws[0]).unwrap().len() > 4096);

        let merged = dir.path().join("merged.profdata");
        let mut merge_args: Vec<&std::ffi::OsStr> = vec!["merge".as_ref(), "-sparse".as_ref()];
        merge_args.extend(profraws.iter().map(|p| p.as_os_str()));
        merge_args.extend(["-o".as_ref(), merged.as_os_str()]);
        let merge = run_profdata(&merge_args);
        assert!(
            merge.status.success(),
            "merge failed: {}",
            String::from_utf8_lossy(&merge.stderr)
        );

        let show = run_profdata(&[
            "show".as_ref(),
            "--all-functions".as_ref(),
            "--counts".as_ref(),
            merged.as_os_str(),
        ]);
        assert!(show.status.success());
        let report = String::from_utf8_lossy(&show.stdout);
        let marker_count = function_count(&report, "coverage_publish_marker");
        assert!(
            matches!(marker_count, Ok(Some(count)) if count > 0),
            "expected positive Function count for coverage_publish_marker, got {marker_count:?} in:\n{report}"
        );
        let unreached_count = function_count(&report, "coverage_publish_unreached_marker");
        assert!(
            matches!(unreached_count, Ok(None | Some(0))),
            "unreached marker must be absent or zero, got {unreached_count:?}"
        );

        // Case C: when a write error (EFBIG with SIGXFSZ ignored) reaches
        // `.fini_array`, publish_file still refuses to publish the truncated file.
        let efbig_dir = tempfile::tempdir().unwrap();
        let efbig_pattern = efbig_dir.path().join("efbig-%p-%10m.profraw");
        let efbig = Command::new(&exe)
            .env("LLVM_PROFILE_FILE", &efbig_pattern)
            .env("LT_COVERAGE_TEST_MODE", "efbig")
            .status()
            .unwrap();
        assert!(efbig.success(), "{efbig:?}");
        assert!(
            files_with_suffix(efbig_dir.path(), ".profraw").is_empty(),
            "EFBIG truncated profile must not be published"
        );
        let efbig_parts = files_with_suffix(efbig_dir.path(), ".profraw.part");
        assert_eq!(efbig_parts.len(), 1);
        assert_eq!(std::fs::metadata(&efbig_parts[0]).unwrap().len(), 4096);
    }
}
