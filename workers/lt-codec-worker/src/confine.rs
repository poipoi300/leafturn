//! Linux confinement: no new privileges, Landlock with no path or port
//! rules, and a seccomp allow-list.
//!
//! Both mechanisms apply to the calling thread and every thread it starts
//! later, so a worker confines itself while it is still single-threaded.
//! Descriptors received before or after (the source, the arena, the socket)
//! keep working; opening anything new does not.

use std::collections::BTreeMap;
use std::io;

#[cfg(coverage)]
use std::os::fd::{BorrowedFd, RawFd};

use landlock::{ABI, Access, AccessFs, AccessNet, LandlockStatus, Ruleset, RulesetAttr, Scope};
#[cfg(coverage)]
use landlock::{PathBeneath, RulesetCreatedAttr};
use lt_format_api::wire::Confinement;
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};

/// The newest Landlock ABI this worker asks for; older kernels enforce what
/// they support.
pub(crate) const LANDLOCK_ABI: ABI = ABI::V9;

/// What serving needs: IO on descriptors already held, memory, threads and
/// clocks. Nothing here creates a socket, a process or a mapping of a new
/// file. `tgkill`, `prctl` and `openat` are added with conditions by
/// [`allow_list`].
const ALLOWED: &[i64] = &[
    libc::SYS_read,
    libc::SYS_write,
    libc::SYS_readv,
    libc::SYS_writev,
    libc::SYS_pread64,
    libc::SYS_close,
    libc::SYS_lseek,
    libc::SYS_fstat,
    libc::SYS_newfstatat,
    libc::SYS_statx,
    libc::SYS_mmap,
    libc::SYS_munmap,
    libc::SYS_mremap,
    libc::SYS_mprotect,
    libc::SYS_madvise,
    libc::SYS_brk,
    libc::SYS_futex,
    libc::SYS_sendmsg,
    libc::SYS_recvmsg,
    libc::SYS_sendto,
    libc::SYS_recvfrom,
    libc::SYS_getrandom,
    libc::SYS_sched_yield,
    libc::SYS_sched_getaffinity,
    libc::SYS_set_robust_list,
    libc::SYS_rseq,
    libc::SYS_gettid,
    libc::SYS_getpid,
    libc::SYS_clock_gettime,
    libc::SYS_clock_nanosleep,
    libc::SYS_nanosleep,
    libc::SYS_rt_sigreturn,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigaction,
    libc::SYS_sigaltstack,
    libc::SYS_membarrier,
    libc::SYS_restart_syscall,
    libc::SYS_exit,
    libc::SYS_exit_group,
];

fn arch() -> TargetArch {
    #[cfg(target_arch = "x86_64")]
    return TargetArch::x86_64;
    #[cfg(target_arch = "aarch64")]
    return TargetArch::aarch64;
}

/// What a worker may do beyond the base allow-list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Allowances {
    /// Duplicate descriptors it already holds, through `fcntl` with
    /// `F_DUPFD_CLOEXEC` and no other command. A duplicate reaches nothing
    /// the original did not; the media worker hands one socket and its
    /// shared memory to several threads this way.
    pub duplicate: bool,
}

/// The allow-list, plus `clone` only for threads (`CLONE_THREAD` set),
/// `tgkill` only within this process (`abort` signals itself), `prctl` for
/// thread naming and profile writes in coverage builds, `openat` only when
/// Landlock guards the filesystem (libraries that probe files then fail
/// with Landlock's `EACCES`), scoped `renameat2` in coverage builds for
/// atomic profile publishing, and whatever `allowances` grant.
fn allow_list(
    pid: u32,
    landlock: bool,
    allowances: Allowances,
    #[cfg(coverage)] profile_dir: Option<RawFd>,
) -> Result<BpfProgram, seccompiler::Error> {
    let mut rules = serving_rules()?;
    let own_process =
        SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, u64::from(pid))?;
    rules.insert(libc::SYS_tgkill, vec![SeccompRule::new(vec![own_process])?]);
    let prctl_option =
        |option| SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, option);
    #[cfg(coverage)]
    let parent_death_signal =
        |signal| SeccompCondition::new(1, SeccompCmpArgLen::Qword, SeccompCmpOp::Eq, signal);
    // LLVM's profile writer suspends the host's parent-death SIGKILL while
    // flushing the profile. Keep these rules out of the shared serving rules
    // used to build the installed plugin's pre-exec filter.
    rules.insert(
        libc::SYS_prctl,
        vec![
            SeccompRule::new(vec![prctl_option(libc::PR_SET_NAME as u64)?])?,
            #[cfg(coverage)]
            SeccompRule::new(vec![prctl_option(libc::PR_GET_PDEATHSIG as u64)?])?,
            #[cfg(coverage)]
            SeccompRule::new(vec![
                prctl_option(libc::PR_SET_PDEATHSIG as u64)?,
                parent_death_signal(0)?,
            ])?,
            #[cfg(coverage)]
            SeccompRule::new(vec![
                prctl_option(libc::PR_SET_PDEATHSIG as u64)?,
                parent_death_signal(libc::SIGKILL as u64)?,
            ])?,
        ],
    );
    if landlock {
        #[cfg(coverage)]
        if let Some(raw_dir) = profile_dir.and_then(|fd| u64::try_from(fd).ok()) {
            // Landlock grants MakeReg on the coverage directory for atomic
            // rename publishing; block creation flags on openat so a worker
            // cannot create arbitrary files there.
            let create_flags = libc::O_CREAT | (libc::O_TMPFILE & !libc::O_DIRECTORY);
            rules.insert(
                libc::SYS_openat,
                vec![SeccompRule::new(vec![SeccompCondition::new(
                    2,
                    SeccompCmpArgLen::Dword,
                    SeccompCmpOp::MaskedEq(u64::from(create_flags.cast_unsigned())),
                    0,
                )?])?],
            );
            let eq_dword = |arg, value| {
                SeccompCondition::new(arg, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, value)
            };
            rules.insert(
                libc::SYS_renameat2,
                vec![SeccompRule::new(vec![
                    eq_dword(0, raw_dir)?,
                    eq_dword(2, raw_dir)?,
                    eq_dword(4, u64::from(libc::RENAME_NOREPLACE))?,
                ])?],
            );
        } else {
            rules.insert(libc::SYS_openat, Vec::new());
        }
        #[cfg(not(coverage))]
        rules.insert(libc::SYS_openat, Vec::new());
    }
    if allowances.duplicate {
        let duplicate = SeccompCondition::new(
            1,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::Eq,
            libc::F_DUPFD_CLOEXEC as u64,
        )?;
        rules.insert(libc::SYS_fcntl, vec![SeccompRule::new(vec![duplicate])?]);
    }
    compile_allow_list(rules)
}

pub(crate) fn serving_rules() -> Result<BTreeMap<i64, Vec<SeccompRule>>, seccompiler::Error> {
    let thread_only = SeccompCondition::new(
        0,
        SeccompCmpArgLen::Qword,
        SeccompCmpOp::MaskedEq(libc::CLONE_THREAD as u64),
        libc::CLONE_THREAD as u64,
    )?;
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> =
        ALLOWED.iter().map(|&call| (call, Vec::new())).collect();
    rules.insert(libc::SYS_clone, vec![SeccompRule::new(vec![thread_only])?]);
    // The earlier filter answers clone3 with ENOSYS so libc falls back to clone.
    rules.insert(libc::SYS_clone3, Vec::new());
    Ok(rules)
}

pub(crate) fn compile_allow_list(
    rules: BTreeMap<i64, Vec<SeccompRule>>,
) -> Result<BpfProgram, seccompiler::Error> {
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        arch(),
    )?;
    Ok(filter.try_into()?)
}

/// Answers `clone3` with ENOSYS. It is installed before [`allow_list`],
/// which does not permit `seccomp(2)` itself; the allow-list allows
/// `clone3`, so this filter's errno is the only one either filter returns.
pub(crate) fn no_clone3() -> Result<BpfProgram, seccompiler::Error> {
    let rules = BTreeMap::from([(libc::SYS_clone3, Vec::new())]);
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::ENOSYS as u32),
        arch(),
    )?;
    Ok(filter.try_into()?)
}

/// What confining achieved, and the step that failed if one did.
#[derive(Debug)]
#[must_use]
pub struct Confined {
    /// What is in force.
    pub report: Confinement,
    /// The first error from the Landlock or seccomp step. The OS error,
    /// such as `ENOMEM`, stays in its source chain, so a caller can tell a
    /// system short of resources from one that refuses. A kernel without
    /// Landlock is no failure: it shows as `landlock_abi` 0. Neither is an
    /// error from Landlock's ABI version query, which the `landlock` crate
    /// takes as "unsupported"; the kernel answers that query without
    /// allocating.
    pub failure: Option<io::Error>,
}

/// Confines the calling thread and its future threads; returns what is in
/// force. A mechanism the kernel lacks is reported, not faked.
pub fn confine() -> Confined {
    confine_with(Allowances::default())
}

fn restrict_landlock(
    #[cfg(coverage)] profile_dir: Option<RawFd>,
) -> Result<landlock::RestrictionStatus, landlock::RulesetError> {
    let ruleset = Ruleset::default()
        .handle_access(AccessFs::from_all(LANDLOCK_ABI))
        .and_then(|ruleset| ruleset.handle_access(AccessNet::from_all(LANDLOCK_ABI)))
        .and_then(|ruleset| ruleset.scope(Scope::from_all(LANDLOCK_ABI)))
        .and_then(|ruleset| ruleset.create());
    #[cfg(coverage)]
    let ruleset = match (ruleset, profile_dir) {
        (Ok(ruleset), Some(dirfd)) => {
            // SAFETY: `dirfd` stays open until `.fini_array` in coverage builds.
            let dir = unsafe { BorrowedFd::borrow_raw(dirfd) };
            ruleset.add_rule(PathBeneath::new(
                dir,
                AccessFs::RemoveFile | AccessFs::MakeReg,
            ))
        }
        (ruleset, _) => ruleset,
    };
    ruleset.and_then(|ruleset| ruleset.restrict_self())
}

/// [`confine`] with the extra `allowances` a worker needs.
pub fn confine_with(allowances: Allowances) -> Confined {
    crate::coverage::keep_profile();
    #[cfg(coverage)]
    let profile_dir = crate::coverage::profile_dir_fd();
    let mut achieved = Confinement::default();
    let ruleset = restrict_landlock(
        #[cfg(coverage)]
        profile_dir,
    );
    let mut failure = None;
    match ruleset {
        Ok(status) => {
            achieved.no_new_privs = status.no_new_privs;
            if let LandlockStatus::Available { effective_abi, .. } = status.landlock {
                achieved.landlock_abi = effective_abi as u8;
            }
        }
        Err(error) => failure = Some(io::Error::other(error)),
    }
    if achieved.no_new_privs {
        let installed = no_clone3()
            .and_then(|program| seccompiler::apply_filter(&program))
            .and_then(|()| {
                allow_list(
                    std::process::id(),
                    achieved.landlock_abi >= 1,
                    allowances,
                    #[cfg(coverage)]
                    profile_dir,
                )
            })
            .and_then(|program| seccompiler::apply_filter(&program));
        match installed {
            Ok(()) => achieved.seccomp = true,
            Err(error) => failure = Some(io::Error::other(error)),
        }
    }
    Confined {
        report: achieved,
        failure,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    use super::*;

    fn tempfile() -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, b"secret").unwrap();
        file
    }

    /// Confines a fresh thread, then reports which escapes failed with what.
    fn in_confined_thread<T: Send + 'static>(
        probe: impl FnOnce(Confinement) -> T + Send + 'static,
    ) -> T {
        std::thread::spawn(move || probe(confine().report))
            .join()
            .unwrap()
    }

    #[test]
    fn parent_death_signal_can_be_suspended_and_restored_only_in_coverage_builds() {
        std::thread::spawn(|| {
            let result = |rc| {
                if rc == 0 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error().raw_os_error())
                }
            };
            let set_signal = |signal: libc::c_ulong| {
                // SAFETY: PR_SET_PDEATHSIG takes an integer signal for this thread.
                result(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, signal) })
            };
            let get_signal = || {
                let mut signal: libc::c_int = -1;
                // SAFETY: signal is writable for the duration of the call.
                result(unsafe { libc::prctl(libc::PR_GET_PDEATHSIG, &raw mut signal) })
                    .map(|()| signal)
            };
            // Match the host's setting before a bundled worker confines itself.
            assert_eq!(set_signal(libc::SIGKILL as libc::c_ulong), Ok(()));
            let confinement = confine().report;
            assert!(confinement.seccomp, "{confinement:?}");

            let before = get_signal();
            let suspend = set_signal(0);
            let suspended = get_signal();
            let restore = set_signal(libc::SIGKILL as libc::c_ulong);
            let restored = get_signal();
            let denied = Some(libc::EPERM);
            assert_eq!(set_signal(libc::SIGTERM as libc::c_ulong), Err(denied));
            assert_eq!(
                set_signal((1 << 32) | libc::SIGKILL as libc::c_ulong),
                Err(denied)
            );

            #[cfg(coverage)]
            let expected = (Ok(libc::SIGKILL), Ok(()), Ok(0), Ok(()), Ok(libc::SIGKILL));
            #[cfg(not(coverage))]
            let expected = (
                Err(denied),
                Err(denied),
                Err(denied),
                Err(denied),
                Err(denied),
            );
            assert_eq!((before, suspend, suspended, restore, restored), expected);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_confined_thread_cannot_open_connect_or_spawn() {
        let file = tempfile();
        let (confinement, open, socket, spawn, fork) = in_confined_thread(move |confinement| {
            let open = std::fs::File::open(file.path())
                .map(drop)
                .map_err(|error| error.raw_os_error());
            let socket = std::net::TcpStream::connect("127.0.0.1:9")
                .map(drop)
                .map_err(|error| error.raw_os_error());
            let spawn = std::process::Command::new("/bin/true")
                .status()
                .map(drop)
                .map_err(|error| error.raw_os_error());
            // SAFETY: a raw fork that is refused never returns in a child.
            let fork = unsafe { libc::syscall(libc::SYS_clone, libc::SIGCHLD, 0, 0, 0, 0) };
            let fork = (fork, std::io::Error::last_os_error().raw_os_error());
            // SAFETY: an integer argument; refused before it takes effect.
            let dumpable = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1) };
            let dumpable = (dumpable, std::io::Error::last_os_error().raw_os_error());
            assert_eq!(
                dumpable,
                (-1, Some(libc::EPERM)),
                "PR_SET_DUMPABLE is refused"
            );
            (confinement, open, socket, spawn, fork)
        });
        assert!(confinement.no_new_privs, "{confinement:?}");
        assert!(confinement.seccomp, "{confinement:?}");
        assert!(confinement.landlock_abi >= 1, "{confinement:?}");
        assert_eq!(open, Err(Some(libc::EACCES)), "Landlock refuses every path");
        assert_eq!(socket, Err(Some(libc::EPERM)));
        assert!(spawn.is_err(), "{spawn:?}");
        assert_eq!(
            fork,
            (-1, Some(libc::EPERM)),
            "clone without CLONE_THREAD is refused"
        );
    }

    #[test]
    fn a_confined_thread_still_serves_held_descriptors_and_starts_threads() {
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        let worked = in_confined_thread(move |_| {
            let mut theirs = theirs;
            std::io::Write::write_all(&mut theirs, b"ok").unwrap();
            let buffer = vec![7_u8; 64 << 20];
            let summed = std::thread::Builder::new()
                .name("named-under-seccomp".into())
                .spawn(move || buffer.iter().map(|&byte| u64::from(byte)).sum::<u64>())
                .unwrap()
                .join()
                .unwrap();
            // SAFETY: signal 0 to this process only checks permission.
            assert_eq!(
                unsafe { libc::kill(libc::getpid(), 0) },
                -1,
                "kill is not on the list"
            );
            let pid = std::process::id().cast_signed();
            // SAFETY: as above, through the allowed own-process tgkill.
            assert_eq!(unsafe { libc::syscall(libc::SYS_tgkill, pid, pid, 0) }, 0);
            let elapsed = std::time::Instant::now().elapsed();
            (summed, elapsed < std::time::Duration::from_secs(1))
        });
        assert_eq!(worked, (7 * (64 << 20), true));
        let mut reply = [0; 2];
        ours.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"ok");
    }

    #[test]
    fn seccomp_alone_refuses_openat_and_foreign_signals() {
        let file = tempfile();
        // Read before confining: getppid is not on the allow-list.
        // SAFETY: getppid has no preconditions.
        let parent = unsafe { libc::getppid() };
        let (open, foreign, rename) = std::thread::spawn(move || {
            // SAFETY: integer arguments only.
            assert_eq!(
                unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) },
                0
            );
            #[cfg(coverage)]
            let synthetic_dir: RawFd = 42;
            seccompiler::apply_filter(
                &allow_list(
                    std::process::id(),
                    false,
                    Allowances::default(),
                    #[cfg(coverage)]
                    Some(synthetic_dir),
                )
                .unwrap(),
            )
            .unwrap();
            let open = std::fs::File::open(file.path())
                .map(drop)
                .map_err(|error| error.raw_os_error());
            // SAFETY: signal 0 only checks permission; nothing is delivered.
            let foreign = unsafe { libc::syscall(libc::SYS_tgkill, parent, parent, 0) };
            let foreign = (foreign, std::io::Error::last_os_error().raw_os_error());
            #[cfg(coverage)]
            let rename_dir = libc::c_long::from(synthetic_dir);
            #[cfg(not(coverage))]
            let rename_dir = libc::c_long::from(libc::AT_FDCWD);
            // SAFETY: valid C strings; denied without Landlock even for a matching dirfd.
            let rename = unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    rename_dir,
                    c"a".as_ptr(),
                    rename_dir,
                    c"b".as_ptr(),
                    libc::c_ulong::from(libc::RENAME_NOREPLACE),
                )
            };
            let rename = (rename, std::io::Error::last_os_error().raw_os_error());
            (open, foreign, rename)
        })
        .join()
        .unwrap();
        assert_eq!(open, Err(Some(libc::EPERM)));
        assert_eq!(
            foreign,
            (-1, Some(libc::EPERM)),
            "seccomp alone refuses tgkill outside this process"
        );
        assert_eq!(
            rename,
            (-1, Some(libc::EPERM)),
            "seccomp alone refuses renameat2 without Landlock"
        );
    }

    /// The OS error at the end of `error`'s source chain.
    fn os_error(error: &(dyn std::error::Error + 'static)) -> Option<i32> {
        if let Some(error) = error.downcast_ref::<io::Error>() {
            if let Some(code) = error.raw_os_error() {
                return Some(code);
            }
            if let Some(inner) = error.get_ref() {
                return os_error(inner);
            }
        }
        error.source().and_then(os_error)
    }

    /// Confines a fresh thread on which `call` fails with `ENOMEM` when
    /// `rule` matches (always, without one); reports what is in force and
    /// the failure's OS error.
    fn confine_short_of_memory(call: i64, rule: Option<SeccompRule>) -> (Confinement, Option<i32>) {
        std::thread::spawn(move || {
            let failing = SeccompFilter::new(
                BTreeMap::from([(call, rule.into_iter().collect())]),
                SeccompAction::Allow,
                SeccompAction::Errno(libc::ENOMEM.cast_unsigned()),
                arch(),
            )
            .unwrap();
            seccompiler::apply_filter(&BpfProgram::try_from(failing).unwrap()).unwrap();
            let confined = confine();
            let errno = confined
                .failure
                .as_ref()
                .and_then(|failure| os_error(failure));
            (confined.report, errno)
        })
        .join()
        .unwrap()
    }

    #[test]
    fn the_first_step_that_fails_is_kept_with_its_os_error() {
        let clean = std::thread::spawn(|| confine().failure.map(|failure| failure.to_string()))
            .join()
            .unwrap();
        assert_eq!(clean, None);
        // Creating the ruleset passes no flags; the ABI version query passes one.
        let creating_ruleset = SeccompRule::new(vec![
            SeccompCondition::new(2, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, 0).unwrap(),
        ])
        .unwrap();
        for call in [
            confine_short_of_memory(libc::SYS_landlock_create_ruleset, Some(creating_ruleset)),
            confine_short_of_memory(libc::SYS_landlock_restrict_self, None),
        ] {
            assert_eq!(call, (Confinement::default(), Some(libc::ENOMEM)));
        }
        let (report, errno) = confine_short_of_memory(libc::SYS_seccomp, None);
        assert!(
            report.no_new_privs && report.landlock_abi >= 1,
            "{report:?}"
        );
        assert!(!report.seccomp, "{report:?}");
        assert_eq!(errno, Some(libc::ENOMEM));
    }

    #[test]
    fn duplicating_held_descriptors_is_allowed_only_when_granted() {
        let file = tempfile();
        let held = std::fs::File::open(file.path()).unwrap();
        let (granted, other_command) = std::thread::spawn(move || {
            let confinement = confine_with(Allowances { duplicate: true }).report;
            assert!(confinement.seccomp, "{confinement:?}");
            let granted = held
                .try_clone()
                .map(drop)
                .map_err(|error| error.raw_os_error());
            // SAFETY: F_GETFL reads flags of a descriptor this thread holds.
            let flags =
                unsafe { libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&held), libc::F_GETFL) };
            let other = (flags, std::io::Error::last_os_error().raw_os_error());
            (granted, other)
        })
        .join()
        .unwrap();
        assert_eq!(granted, Ok(()));
        assert_eq!(
            other_command,
            (-1, Some(libc::EPERM)),
            "only F_DUPFD_CLOEXEC"
        );
        let held = std::fs::File::open(file.path()).unwrap();
        let refused = in_confined_thread(move |_| {
            held.try_clone()
                .map(drop)
                .map_err(|error| error.raw_os_error())
        });
        assert_eq!(refused, Err(Some(libc::EPERM)), "not granted by default");
    }

    #[test]
    fn path_metadata_stays_visible_under_confinement() {
        // A known gap: Landlock does not govern stat, and glibc's fstat is
        // newfstatat, so a confined worker can still learn whether a path
        // exists and its size, though not read it.
        let file = tempfile();
        let (metadata, read) = in_confined_thread(move |_| {
            (
                std::fs::metadata(file.path()).is_ok(),
                std::fs::read(file.path()).is_ok(),
            )
        });
        assert_eq!((metadata, read), (true, false));
    }

    #[test]
    fn profile_publish_rename_is_scoped_and_only_in_coverage_builds() {
        #[cfg(not(coverage))]
        {
            let denied = in_confined_thread(|confinement| {
                assert!(confinement.seccomp, "{confinement:?}");
                // SAFETY: valid C strings and AT_FDCWD; denied outside coverage builds.
                let rc = unsafe {
                    libc::syscall(
                        libc::SYS_renameat2,
                        libc::AT_FDCWD,
                        c"a".as_ptr(),
                        libc::AT_FDCWD,
                        c"b".as_ptr(),
                        libc::c_ulong::from(libc::RENAME_NOREPLACE),
                    )
                };
                (rc, std::io::Error::last_os_error().raw_os_error())
            });
            assert_eq!(denied, (-1, Some(libc::EPERM)));
        }

        #[cfg(coverage)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt as _;

            let dir = tempfile::tempdir().unwrap();
            let sub = dir.path().join("sub");
            std::fs::create_dir(&sub).unwrap();
            let existing = dir.path().join("existing.txt");
            std::fs::write(&existing, b"secret").unwrap();
            std::fs::write(dir.path().join("staged.part"), b"data").unwrap();
            let dir_c = CString::new(dir.path().as_os_str().as_bytes()).unwrap();
            // SAFETY: `dir_c` is a valid C string for an existing directory.
            let dirfd = unsafe {
                libc::open(
                    dir_c.as_ptr(),
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            assert!(dirfd >= 0);
            let existing_clone = existing.clone();
            let result = std::thread::spawn(move || {
                let status = restrict_landlock(Some(dirfd)).unwrap();
                assert!(status.no_new_privs);
                seccompiler::apply_filter(&no_clone3().unwrap()).unwrap();
                seccompiler::apply_filter(
                    &allow_list(std::process::id(), true, Allowances::default(), Some(dirfd))
                        .unwrap(),
                )
                .unwrap();

                let raw = libc::c_ulong::from(u32::try_from(dirfd).unwrap());
                let noreplace = libc::c_ulong::from(libc::RENAME_NOREPLACE);
                let rename = |old_d: libc::c_long,
                              old: &std::ffi::CStr,
                              new_d: libc::c_long,
                              new: &std::ffi::CStr,
                              flags: libc::c_ulong| {
                    // SAFETY: valid C strings and descriptor arguments.
                    let rc = unsafe {
                        libc::syscall(
                            libc::SYS_renameat2,
                            old_d,
                            old.as_ptr(),
                            new_d,
                            new.as_ptr(),
                            flags,
                        )
                    };
                    if rc == 0 {
                        Ok(())
                    } else {
                        Err(std::io::Error::last_os_error().raw_os_error())
                    }
                };
                let open_create = |path: &std::ffi::CStr, flags: libc::c_int| {
                    // SAFETY: valid C string and directory fd.
                    let fd =
                        unsafe { libc::openat(dirfd, path.as_ptr(), flags, 0o600 as libc::c_uint) };
                    if fd >= 0 {
                        // SAFETY: fd was returned by openat.
                        unsafe {
                            let _ = libc::close(fd);
                        }
                        Ok(())
                    } else {
                        Err(std::io::Error::last_os_error().raw_os_error())
                    }
                };

                let open_existing = std::fs::File::open(&existing_clone)
                    .map(drop)
                    .map_err(|e| e.raw_os_error());
                let create_rdonly = open_create(c"created", libc::O_CREAT | libc::O_RDONLY);
                let create_accmode3 = open_create(c"created", libc::O_CREAT | 3);
                let create_tmpfile = open_create(c".", libc::O_TMPFILE | libc::O_RDWR);
                let bad_flags = rename(
                    raw.cast_signed(),
                    c"staged.part",
                    raw.cast_signed(),
                    c"staged.profraw",
                    0,
                );
                let bad_oldfd = rename(
                    libc::AT_FDCWD.into(),
                    c"staged.part",
                    raw.cast_signed(),
                    c"staged.profraw",
                    noreplace,
                );
                let bad_newfd = rename(
                    raw.cast_signed(),
                    c"staged.part",
                    libc::AT_FDCWD.into(),
                    c"staged.profraw",
                    noreplace,
                );
                let cross_sub = rename(
                    raw.cast_signed(),
                    c"staged.part",
                    raw.cast_signed(),
                    c"sub/staged.profraw",
                    noreplace,
                );
                let escape_up = rename(
                    raw.cast_signed(),
                    c"staged.part",
                    raw.cast_signed(),
                    c"../staged.profraw",
                    noreplace,
                );
                let ok_publish = rename(
                    raw.cast_signed(),
                    c"staged.part",
                    raw.cast_signed(),
                    c"staged.profraw",
                    noreplace,
                );
                (
                    open_existing,
                    create_rdonly,
                    create_accmode3,
                    create_tmpfile,
                    bad_flags,
                    bad_oldfd,
                    bad_newfd,
                    cross_sub,
                    escape_up,
                    ok_publish,
                )
            })
            .join()
            .unwrap();
            // SAFETY: `dirfd` is owned by this test.
            unsafe {
                let _ = libc::close(dirfd);
            }
            assert_eq!(
                result.0,
                Err(Some(libc::EACCES)),
                "open existing file denied by Landlock"
            );
            assert_eq!(
                result.1,
                Err(Some(libc::EPERM)),
                "openat(O_CREAT|O_RDONLY) denied"
            );
            assert_eq!(result.2, Err(Some(libc::EPERM)), "openat(O_CREAT|3) denied");
            assert_eq!(
                result.3,
                Err(Some(libc::EPERM)),
                "openat(O_TMPFILE|O_RDWR) denied"
            );
            assert!(!dir.path().join("created").exists());
            assert_eq!(result.4, Err(Some(libc::EPERM)), "flags=0 denied");
            assert_eq!(result.5, Err(Some(libc::EPERM)), "wrong olddirfd denied");
            assert_eq!(result.6, Err(Some(libc::EPERM)), "wrong newdirfd denied");
            assert_eq!(
                result.7,
                Err(Some(libc::EXDEV)),
                "cross-subdir rename denied without Refer"
            );
            assert_eq!(
                result.8,
                Err(Some(libc::EACCES)),
                "parent escape denied by Landlock"
            );
            assert_eq!(result.9, Ok(()), "scoped RENAME_NOREPLACE succeeds");
            assert!(dir.path().join("staged.profraw").exists());
            assert!(!dir.path().join("staged.part").exists());
        }
    }
}
