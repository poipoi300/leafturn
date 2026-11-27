//! Host-side policy for installed workers, built before fork and enforced before exec.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

use landlock::{
    ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, Ruleset, RulesetAttr,
    RulesetCreatedAttr, Scope,
};
use lt_format_api::wire::WORKER_FD;
use seccompiler::{BpfProgram, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompRule};

use crate::confine::{LANDLOCK_ABI, compile_allow_list, no_clone3, serving_rules};

/// The descriptor-based exec operation used to enter a sealed payload.
pub const SEALED_EXEC_FLAGS: libc::c_int = libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW;

/// A Landlock ruleset and seccomp programs ready for the single-threaded child.
pub struct ExecConfinement {
    ruleset: OwnedFd,
    abi: u8,
    no_clone3: BpfProgram,
    allow: BpfProgram,
}

impl ExecConfinement {
    /// Builds the policy for a sealed executable descriptor and optional system ELF
    /// interpreter. The runtime entries must be trusted regular files.
    ///
    /// # Errors
    /// Landlock is unavailable, a rule could not be installed, or BPF compilation failed.
    pub fn prepare(
        executable: RawFd,
        interpreter: Option<BorrowedFd<'_>>,
        libraries: &[BorrowedFd<'_>],
    ) -> io::Result<Self> {
        let abi = landlock_abi()?;
        let ruleset = ruleset_for(abi)?;
        let ruleset = if let Some(interpreter) = interpreter {
            ruleset
                .add_rule(PathBeneath::new(
                    interpreter,
                    AccessFs::Execute | AccessFs::ReadFile,
                ))
                .map_err(io::Error::other)?
        } else {
            ruleset
        };
        let ruleset = libraries
            .iter()
            .try_fold(ruleset, |ruleset, file| {
                ruleset.add_rule(PathBeneath::new(*file, AccessFs::ReadFile))
            })
            .map_err(io::Error::other)?;
        let fd = Option::<OwnedFd>::from(ruleset)
            .ok_or_else(|| io::Error::from(io::ErrorKind::Unsupported))?;
        // The child reserves descriptors 0 through WORKER_FD for stdio and IPC.
        // SAFETY: fcntl duplicates a live descriptor and transfers ownership of the copy.
        let duplicate =
            unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, WORKER_FD + 1) };
        if duplicate < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fcntl returned a new, owned descriptor.
        let ruleset = unsafe { OwnedFd::from_raw_fd(duplicate) };
        Ok(Self {
            ruleset,
            abi: abi as u8,
            no_clone3: no_clone3().map_err(io::Error::other)?,
            allow: allow_list(executable).map_err(io::Error::other)?,
        })
    }

    /// The Landlock ABI this policy enforces after [`Self::apply`] succeeds.
    #[must_use]
    pub const fn landlock_abi(&self) -> u8 {
        self.abi
    }

    /// Applies the prepared Landlock and seccomp policy without allocating.
    ///
    /// # Errors
    /// Any failed kernel operation. The caller must exit the child on error.
    ///
    /// # Safety
    /// Call in the single-threaded child, with the prepared ruleset descriptor open.
    pub unsafe fn apply(&self) -> io::Result<()> {
        // SAFETY: these calls take only integer arguments and the ruleset is open.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0
            || unsafe {
                libc::syscall(
                    libc::SYS_landlock_restrict_self,
                    self.ruleset.as_raw_fd(),
                    0,
                )
            } != 0
        {
            return Err(io::Error::last_os_error());
        }
        // seccompiler's single-threaded installer calls prctl and seccomp on the
        // precompiled slices. Its syscall errors contain an errno without allocating.
        for filter in [&self.no_clone3, &self.allow] {
            seccompiler::apply_filter(filter).map_err(|error| match error {
                seccompiler::Error::Prctl(error) | seccompiler::Error::Seccomp(error) => error,
                _ => io::Error::from_raw_os_error(libc::EINVAL),
            })?;
        }
        Ok(())
    }
}

fn ruleset_for(abi: ABI) -> io::Result<landlock::RulesetCreated> {
    let baseline = AccessFs::from_all(ABI::V1);
    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(baseline)
        .map_err(io::Error::other)?
        .set_compatibility(CompatLevel::BestEffort);
    let extra_fs = AccessFs::from_all(abi) & !baseline;
    let network = AccessNet::from_all(abi);
    let scope = Scope::from_all(abi);

    // The crate rejects empty masks before checking kernel compatibility.
    if !extra_fs.is_empty() {
        ruleset = ruleset.handle_access(extra_fs).map_err(io::Error::other)?;
    }
    if !network.is_empty() {
        ruleset = ruleset.handle_access(network).map_err(io::Error::other)?;
    }
    if !scope.is_empty() {
        ruleset = ruleset.scope(scope).map_err(io::Error::other)?;
    }

    ruleset
        .create()
        .map(|ruleset| ruleset.set_compatibility(CompatLevel::HardRequirement))
        .map_err(io::Error::other)
}

fn landlock_abi() -> io::Result<ABI> {
    // SAFETY: null attributes and the version flag query support without creating a ruleset.
    let version = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            1u32,
        )
    };
    if version < 0 {
        return Err(io::Error::last_os_error());
    }
    if version == 0 {
        return Err(io::Error::from(io::ErrorKind::Unsupported));
    }
    let supported = version.min(LANDLOCK_ABI as libc::c_long);
    Ok(ABI::from(
        i32::try_from(supported).expect("known ABI fits i32"),
    ))
}

fn allow_list(executable: RawFd) -> Result<BpfProgram, seccompiler::Error> {
    let mut rules = serving_rules()?;
    rules.insert(libc::SYS_set_tid_address, Vec::new());
    rules.insert(libc::SYS_ppoll, Vec::new());
    #[cfg(target_arch = "x86_64")]
    for call in [libc::SYS_arch_prctl, libc::SYS_poll, libc::SYS_getrlimit] {
        rules.insert(call, Vec::new());
    }

    let eq =
        |arg, value| SeccompCondition::new(arg, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, value);
    // The launcher reserves this number above the child's descriptor limit.
    // Landlock still checks named execution, including paths passed to execveat.
    rules.insert(
        libc::SYS_execveat,
        vec![SeccompRule::new(vec![
            eq(0, u64::from(executable.cast_unsigned()))?,
            eq(4, SEALED_EXEC_FLAGS as u64)?,
        ])?],
    );
    rules.insert(
        libc::SYS_prctl,
        vec![
            SeccompRule::new(vec![eq(0, libc::PR_SET_NAME as u64)?])?,
            SeccompRule::new(vec![eq(0, libc::PR_SET_DUMPABLE as u64)?, eq(1, 0)?])?,
        ],
    );
    rules.insert(
        libc::SYS_prlimit64,
        vec![SeccompRule::new(vec![
            eq(0, 0)?,
            SeccompCondition::new(2, SeccompCmpArgLen::Qword, SeccompCmpOp::Eq, 0)?,
        ])?],
    );
    // Landlock governs which files the loader can open. Keep openat read-only
    // even on older Landlock ABIs that cannot mediate truncation.
    let denied = libc::O_ACCMODE
        | libc::O_CREAT
        | libc::O_TRUNC
        | libc::O_PATH
        | (libc::O_TMPFILE & !libc::O_DIRECTORY);
    rules.insert(
        libc::SYS_openat,
        vec![SeccompRule::new(vec![SeccompCondition::new(
            2,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::MaskedEq(u64::from(denied.cast_unsigned())),
            0,
        )?])?],
    );
    compile_allow_list(rules)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruleset_accepts_flag_sets_from_older_abis() {
        let host = landlock_abi().unwrap();
        for abi in [ABI::V1, ABI::V2, ABI::V3, ABI::V4, ABI::V5, ABI::V6] {
            if (abi as u8) <= host as u8 {
                let ruleset = ruleset_for(abi).unwrap_or_else(|error| panic!("{abi:?}: {error}"));
                assert!(Option::<OwnedFd>::from(ruleset).is_some(), "{abi:?}");
            }
        }
    }
}
