//! The trusted, single-threaded worker installs this policy before reading stdin.

use std::io;
#[cfg(coverage)]
use std::os::fd::{BorrowedFd, RawFd};

use landlock::{
    ABI, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetStatus,
};
#[cfg(coverage)]
use landlock::{PathBeneath, RulesetCreatedAttr};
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
    // Keep `keep_profile` after `close_range` so its staged profile and
    // directory descriptor survive until `.fini_array`.
    lt_codec_worker::keep_profile();
    #[cfg(coverage)]
    let profile_dir = lt_codec_worker::profile_dir_fd();
    reset_fatal_signals()?;
    restrict_files(
        #[cfg(coverage)]
        profile_dir,
    )?;
    seccompiler::apply_filter(
        &allow_list(
            #[cfg(coverage)]
            profile_dir,
        )
        .map_err(io::Error::other)?,
    )
    .map_err(io::Error::other)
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

fn restrict_files(#[cfg(coverage)] profile_dir: Option<RawFd>) -> io::Result<()> {
    // Require the full first ABI. No rules grant access to any path except,
    // in coverage builds only, same-directory regular-file rename inside the
    // pre-opened profile directory. The seccomp policy denies path and socket
    // syscalls on every supported ABI.
    let ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V1))
        .and_then(|ruleset| ruleset.create())
        .map_err(io::Error::other)?;
    #[cfg(coverage)]
    let ruleset = if let Some(dirfd) = profile_dir {
        // SAFETY: `dirfd` stays open until `.fini_array` in coverage builds.
        let dir = unsafe { BorrowedFd::borrow_raw(dirfd) };
        ruleset
            .add_rule(PathBeneath::new(
                dir,
                AccessFs::RemoveFile | AccessFs::MakeReg,
            ))
            .map_err(io::Error::other)?
    } else {
        ruleset
    };
    let status = ruleset.restrict_self().map_err(io::Error::other)?;
    if status.ruleset != RulesetStatus::FullyEnforced || !status.no_new_privs {
        return Err(io::Error::other("Landlock or no_new_privs unavailable"));
    }
    Ok(())
}

fn allow_list(
    #[cfg(coverage)] profile_dir: Option<RawFd>,
) -> Result<BpfProgram, seccompiler::Error> {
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
        libc::SYS_getpid,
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
    #[cfg(coverage)]
    if let Some(raw_dir) = profile_dir.and_then(|fd| u64::try_from(fd).ok()) {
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
    }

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
            restrict_files(
                #[cfg(coverage)]
                None,
            )
            .unwrap();
            assert_eq!(
                File::open(path).unwrap_err().raw_os_error(),
                Some(libc::EACCES)
            );
            seccompiler::apply_filter(
                &allow_list(
                    #[cfg(coverage)]
                    None,
                )
                .unwrap(),
            )
            .unwrap();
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
            // SAFETY: valid C strings and AT_FDCWD; denied without a staged profile dir.
            let rename = unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    libc::AT_FDCWD,
                    c"a".as_ptr(),
                    libc::AT_FDCWD,
                    c"b".as_ptr(),
                    libc::c_ulong::from(libc::RENAME_NOREPLACE),
                )
            };
            assert_eq!(rename, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
        })
        .join()
        .unwrap();
    }

    #[cfg(coverage)]
    #[test]
    fn coverage_profile_rename_is_restricted_to_the_staged_directory() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;
        use std::path::PathBuf;

        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(std::env::temp_dir().join(format!(
            "lt-script-linux-cov-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        )));
        std::fs::create_dir_all(&dir.0).unwrap();
        let existing = dir.0.join("existing.txt");
        std::fs::write(&existing, b"secret").unwrap();
        std::fs::write(dir.0.join("staged.part"), b"profile").unwrap();
        let dir_c = CString::new(dir.0.as_os_str().as_bytes()).unwrap();
        // SAFETY: `dir_c` is a valid C string for an existing directory.
        let dirfd = unsafe {
            libc::open(
                dir_c.as_ptr(),
                libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        assert!(dirfd >= 0);

        let existing_clone = existing.clone();
        let outcome = std::thread::spawn(move || {
            restrict_files(Some(dirfd)).unwrap();
            let landlock_open = File::open(&existing_clone)
                .map(drop)
                .map_err(|e| e.raw_os_error());
            seccompiler::apply_filter(&allow_list(Some(dirfd)).unwrap()).unwrap();
            let seccomp_open = File::open(&existing_clone)
                .map(drop)
                .map_err(|e| e.raw_os_error());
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
                    Err(io::Error::last_os_error().raw_os_error())
                }
            };
            let bad_flags = rename(
                raw.cast_signed(),
                c"staged.part",
                raw.cast_signed(),
                c"staged.profraw",
                0,
            );
            let bad_old_dir = rename(
                libc::AT_FDCWD.into(),
                c"staged.part",
                raw.cast_signed(),
                c"staged.profraw",
                noreplace,
            );
            let bad_new_dir = rename(
                raw.cast_signed(),
                c"staged.part",
                libc::AT_FDCWD.into(),
                c"staged.profraw",
                noreplace,
            );
            let escape = rename(
                raw.cast_signed(),
                c"staged.part",
                raw.cast_signed(),
                c"../staged.profraw",
                noreplace,
            );
            let ok = rename(
                raw.cast_signed(),
                c"staged.part",
                raw.cast_signed(),
                c"staged.profraw",
                noreplace,
            );
            (
                landlock_open,
                seccomp_open,
                bad_flags,
                bad_old_dir,
                bad_new_dir,
                escape,
                ok,
            )
        })
        .join()
        .unwrap();
        // SAFETY: `dirfd` is owned by this test.
        unsafe {
            let _ = libc::close(dirfd);
        }
        assert_eq!(outcome.0, Err(Some(libc::EACCES)));
        assert_eq!(outcome.1, Err(Some(libc::EPERM)));
        assert_eq!(outcome.2, Err(Some(libc::EPERM)));
        assert_eq!(outcome.3, Err(Some(libc::EPERM)));
        assert_eq!(outcome.4, Err(Some(libc::EPERM)));
        assert_eq!(outcome.5, Err(Some(libc::EACCES)));
        assert_eq!(outcome.6, Ok(()));
        assert!(dir.0.join("staged.profraw").exists());
    }
}
