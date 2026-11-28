//! The trusted, single-threaded worker installs this policy before reading stdin.

use std::io;

use landlock::{
    ABI, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetStatus,
};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule,
};

pub(super) const STARTUP_REFUSED: u8 = 78;

// The default VM heap is 16 MiB and the input frame is at most 8 MiB.
// Allow room for decoded snapshots, compiler temporaries, allocator overhead,
// the stack, and executable/library mappings, all charged to the same limit.
const ADDRESS_SPACE_BYTES: libc::rlim_t = 256 << 20;

pub(super) fn confine() -> io::Result<()> {
    // Landlock and the seccomp installer restrict the calling thread.
    if !lt_codec_worker::single_threaded()? {
        return Err(io::Error::other("script worker has more than one thread"));
    }
    // RLIMIT_CORE alone does not prevent a piped core dump.
    // SAFETY: PR_SET_DUMPABLE takes an integer argument and touches no memory.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0 as libc::c_ulong) } != 0 {
        return Err(io::Error::last_os_error());
    }
    cap_address_space()?;
    // SAFETY: the worker owns its descriptor table. Close all inherited
    // descriptors except the private stdin/stdout and the discarded stderr.
    if unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) } != 0 {
        return Err(io::Error::last_os_error());
    }
    lt_codec_worker::keep_profile();
    reset_fatal_signals()?;
    restrict_files()?;
    seccompiler::apply_filter(&allow_list().map_err(io::Error::other)?).map_err(io::Error::other)
}

fn reset_fatal_signals() -> io::Result<()> {
    // Rust's stack-overflow handler restores the default action on unrelated
    // faults. Do this before seccomp blocks sigaction so a fault can terminate.
    // SAFETY: a zeroed Linux sigaction has an empty mask, no flags and no restorer.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = libc::SIG_DFL;
    for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGABRT] {
        // SAFETY: action is valid initialized input. The old action is unused.
        if unsafe { libc::sigaction(signal, &raw const action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn cap_address_space() -> io::Result<()> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is valid writable storage for getrlimit and is fully initialized.
    if unsafe { libc::getrlimit(libc::RLIMIT_AS, &raw mut limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    limit.rlim_cur = limit.rlim_cur.min(ADDRESS_SPACE_BYTES);
    limit.rlim_max = limit.rlim_cur;
    // SAFETY: `limit` is a valid input to setrlimit.
    if unsafe { libc::setrlimit(libc::RLIMIT_AS, &raw const limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn restrict_files() -> io::Result<()> {
    // Require the full first ABI. No rules grant access to any path. The
    // seccomp policy denies path and socket syscalls on every supported ABI.
    let status = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V1))
        .and_then(|ruleset| ruleset.create())
        .and_then(|ruleset| ruleset.restrict_self())
        .map_err(io::Error::other)?;
    if status.ruleset != RulesetStatus::FullyEnforced || !status.no_new_privs {
        return Err(io::Error::other("Landlock or no_new_privs unavailable"));
    }
    Ok(())
}

fn allow_list() -> Result<BpfProgram, seccompiler::Error> {
    // Stdio, memory management, seeding, clocks, signal handling and exit.
    let mut rules = [
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_readv,
        libc::SYS_writev,
        libc::SYS_close,
        libc::SYS_brk,
        libc::SYS_mremap,
        libc::SYS_munmap,
        libc::SYS_madvise,
        libc::SYS_getrandom,
        libc::SYS_futex,
        libc::SYS_clock_gettime,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigreturn,
        libc::SYS_exit,
        libc::SYS_exit_group,
        #[cfg(coverage)]
        libc::SYS_lseek,
        #[cfg(coverage)]
        libc::SYS_fstat,
    ]
    .into_iter()
    .map(|call| (call, Vec::new()))
    .collect::<std::collections::BTreeMap<_, _>>();
    let non_executable = SeccompCondition::new(
        2,
        SeccompCmpArgLen::Dword,
        SeccompCmpOp::MaskedEq(libc::PROT_EXEC as u64),
        0,
    )?;
    let anonymous = SeccompCondition::new(
        3,
        SeccompCmpArgLen::Dword,
        SeccompCmpOp::MaskedEq(libc::MAP_ANONYMOUS as u64),
        libc::MAP_ANONYMOUS as u64,
    )?;
    rules.insert(
        libc::SYS_mprotect,
        vec![SeccompRule::new(vec![non_executable.clone()])?],
    );
    rules.insert(
        libc::SYS_mmap,
        vec![SeccompRule::new(vec![non_executable, anonymous])?],
    );

    // LLVM checks the parent-death signal before flushing its pre-opened file.
    #[cfg(coverage)]
    rules.insert(
        libc::SYS_prctl,
        vec![SeccompRule::new(vec![SeccompCondition::new(
            0,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::Eq,
            libc::PR_GET_PDEATHSIG as u64,
        )?])?],
    );

    SeccompFilter::new(
        rules,
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        std::env::consts::ARCH.try_into()?,
    )?
    .try_into()
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use std::{fs::File, net::TcpListener};

    use super::*;

    #[test]
    fn landlock_denies_file_access_and_seccomp_denies_file_and_socket_creation() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert!(File::open(path).is_ok());
        std::thread::spawn(move || {
            restrict_files().unwrap();
            assert_eq!(
                File::open(path).unwrap_err().raw_os_error(),
                Some(libc::EACCES)
            );
            seccompiler::apply_filter(&allow_list().unwrap()).unwrap();
            assert_eq!(
                File::open(path).unwrap_err().raw_os_error(),
                Some(libc::EPERM)
            );
            assert_eq!(
                TcpListener::bind(("127.0.0.1", 0))
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::EPERM)
            );
        })
        .join()
        .unwrap();
    }
}
