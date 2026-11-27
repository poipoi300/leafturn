//! Linux confinement: no new privileges, Landlock with no path or port
//! rules, and a seccomp allow-list.
//!
//! Both mechanisms apply to the calling thread and every thread it starts
//! later, so a worker confines itself while it is still single-threaded.
//! Descriptors received before or after (the source, the arena, the socket)
//! keep working; opening anything new does not.

use std::collections::BTreeMap;

use landlock::{ABI, Access, AccessFs, AccessNet, LandlockStatus, Ruleset, RulesetAttr, Scope};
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
/// with Landlock's `EACCES`), and whatever `allowances` grant.
fn allow_list(
    pid: u32,
    landlock: bool,
    allowances: Allowances,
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

/// Confines the calling thread and its future threads; returns what is in
/// force. A mechanism the kernel lacks is reported, not faked.
#[must_use]
pub fn confine() -> Confinement {
    confine_with(Allowances::default())
}

/// [`confine`] with the extra `allowances` a worker needs.
#[must_use]
pub fn confine_with(allowances: Allowances) -> Confinement {
    crate::coverage::keep_profile();
    let mut achieved = Confinement::default();
    let ruleset = Ruleset::default()
        .handle_access(AccessFs::from_all(LANDLOCK_ABI))
        .and_then(|ruleset| ruleset.handle_access(AccessNet::from_all(LANDLOCK_ABI)))
        .and_then(|ruleset| ruleset.scope(Scope::from_all(LANDLOCK_ABI)))
        .and_then(|ruleset| ruleset.create())
        .and_then(|ruleset| ruleset.restrict_self());
    if let Ok(status) = ruleset {
        achieved.no_new_privs = status.no_new_privs;
        if let LandlockStatus::Available { effective_abi, .. } = status.landlock {
            achieved.landlock_abi = effective_abi as u8;
        }
    }
    if achieved.no_new_privs {
        let installed = no_clone3()
            .and_then(|program| seccompiler::apply_filter(&program))
            .and_then(|()| allow_list(std::process::id(), achieved.landlock_abi >= 1, allowances))
            .and_then(|program| seccompiler::apply_filter(&program));
        achieved.seccomp = installed.is_ok();
    }
    achieved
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
        std::thread::spawn(move || probe(confine())).join().unwrap()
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
            let confinement = confine();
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
        let (open, foreign) = std::thread::spawn(move || {
            // SAFETY: integer arguments only.
            assert_eq!(
                unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) },
                0
            );
            seccompiler::apply_filter(
                &allow_list(std::process::id(), false, Allowances::default()).unwrap(),
            )
            .unwrap();
            let open = std::fs::File::open(file.path())
                .map(drop)
                .map_err(|error| error.raw_os_error());
            // SAFETY: signal 0 only checks permission; nothing is delivered.
            let foreign = unsafe { libc::syscall(libc::SYS_tgkill, parent, parent, 0) };
            (
                open,
                (foreign, std::io::Error::last_os_error().raw_os_error()),
            )
        })
        .join()
        .unwrap();
        assert_eq!(open, Err(Some(libc::EPERM)));
        assert_eq!(
            foreign,
            (-1, Some(libc::EPERM)),
            "seccomp alone refuses tgkill outside this process"
        );
    }

    #[test]
    fn duplicating_held_descriptors_is_allowed_only_when_granted() {
        let file = tempfile();
        let held = std::fs::File::open(file.path()).unwrap();
        let (granted, other_command) = std::thread::spawn(move || {
            let confinement = confine_with(Allowances { duplicate: true });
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
}
