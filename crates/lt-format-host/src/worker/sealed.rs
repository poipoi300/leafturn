//! Preparation and exec for independently installed native plugins.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::ptr;

use lt_codec_worker::{ExecConfinement, SEALED_EXEC_FLAGS};
use lt_format_api::wire::{Confinement, WORKER_FD, WORKER_FD_ENV};
use rustix::fs::{
    AtFlags, FileType, Mode, OFlags, StatVfsMountFlags, StatxFlags, fstat, fstatvfs, open, statx,
};

#[cfg(target_arch = "x86_64")]
const INTERPRETER: &str = "/lib64/ld-linux-x86-64.so.2";
#[cfg(target_arch = "aarch64")]
const INTERPRETER: &str = "/lib/ld-linux-aarch64.so.1";
#[cfg(target_arch = "x86_64")]
const MULTIARCH_DIRS: &[&str] = &["/usr/lib/x86_64-linux-gnu", "/lib/x86_64-linux-gnu"];
#[cfg(target_arch = "aarch64")]
const MULTIARCH_DIRS: &[&str] = &["/usr/lib/aarch64-linux-gnu", "/lib/aarch64-linux-gnu"];
#[cfg(target_arch = "x86_64")]
const ELF_MACHINE: u16 = 62;
#[cfg(target_arch = "aarch64")]
const ELF_MACHINE: u16 = 183;

const LIBRARY_DIRS: &[&str] = &["/usr/lib64", "/lib64", "/usr/lib", "/lib"];
const RUNTIME_LIBRARIES: &[&str] = &[
    "libc.so.6",
    "libgcc_s.so.1",
    "libm.so.6",
    "libdl.so.2",
    "libpthread.so.0",
    "librt.so.1",
];
const ELF_HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;

pub(super) struct SealedLaunch {
    executable: OwnedFd,
    confinement: ExecConfinement,
    environment: CString,
}

impl SealedLaunch {
    pub(super) fn prepare(payload: OwnedFd) -> io::Result<Self> {
        let file = File::from(payload);
        let mut loader = None;
        let mut libraries = Vec::new();
        if uses_system_loader(&file)? {
            loader = Some(system_file(Path::new(INTERPRETER))?);
            for dir in MULTIARCH_DIRS.iter().chain(LIBRARY_DIRS) {
                for name in RUNTIME_LIBRARIES {
                    match system_file(&Path::new(dir).join(name)) {
                        Ok(fd) => libraries.push(fd),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        // Reserve the bootstrap descriptor outside the child's future descriptor
        // allocation range. It closes on exec and cannot be reallocated there.
        let executable = rustix::io::fcntl_dupfd_cloexec(&file, 512)?;
        let confinement = ExecConfinement::prepare(
            executable.as_raw_fd(),
            loader.as_ref().map(AsFd::as_fd),
            &libraries.iter().map(AsFd::as_fd).collect::<Vec<_>>(),
        )?;
        Ok(Self {
            executable,
            confinement,
            environment: CString::new(format!("{WORKER_FD_ENV}={WORKER_FD}"))
                .expect("the protocol descriptor has a fixed environment key"),
        })
    }

    /// A successful spawn has passed every setup syscall before exec.
    pub(super) const fn report(&self) -> Confinement {
        Confinement {
            no_new_privs: true,
            landlock_abi: self.confinement.landlock_abi(),
            seccomp: true,
        }
    }

    /// Runs in Command's child after its stdio and the protocol fd are ready.
    pub(super) unsafe fn exec(&self) -> io::Result<()> {
        let executable = self.executable.as_raw_fd();
        let bound = u64::from(executable.cast_unsigned());
        let nofile = libc::rlimit {
            rlim_cur: bound,
            rlim_max: bound,
        };
        // Keep Command's CLOEXEC failure pipe open until the exec succeeds.
        // SAFETY: close_range marks descriptors CLOEXEC, and nofile lives through setrlimit.
        if unsafe {
            libc::syscall(
                libc::SYS_close_range,
                WORKER_FD.cast_unsigned() + 1,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            )
        } != 0
            || unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const nofile) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: this is the single-threaded child and the ruleset is still open.
        unsafe { self.confinement.apply()? };
        let argv = [c"leafturn-plugin".as_ptr(), ptr::null()];
        let envp = [self.environment.as_ptr(), ptr::null()];
        // SAFETY: the payload is sealed and open. Both lists and all strings are
        // NUL terminated. On failure Command forwards the errno to the parent.
        unsafe {
            libc::syscall(
                libc::SYS_execveat,
                executable,
                c"".as_ptr(),
                argv.as_ptr(),
                envp.as_ptr(),
                SEALED_EXEC_FLAGS,
            );
        }
        Err(io::Error::last_os_error())
    }
}

fn system_file(path: &Path) -> io::Result<OwnedFd> {
    let fd = open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?;
    let stat = fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_mode & 0o022 != 0
        || (stat.st_uid != 0 && !read_only_usr_library(&fd)?)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a trusted system runtime file", path.display()),
        ));
    }
    Ok(fd)
}

fn read_only_usr_library(fd: &OwnedFd) -> io::Result<bool> {
    if !fstatvfs(fd)?.f_flag.contains(StatVfsMountFlags::RDONLY) {
        return Ok(false);
    }
    // The namespace supplies the system runtime. When it maps root's UID
    // away, accept only files on its read-only /usr mount itself, excluding
    // separate mounts below it.
    let usr = open(
        "/usr",
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mount = |file| statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID);
    let system = mount(&usr)?;
    let runtime = mount(fd)?;
    if system.stx_mask & runtime.stx_mask & StatxFlags::MNT_ID.bits() == 0
        || system.stx_mnt_id != runtime.stx_mnt_id
    {
        return Ok(false);
    }
    let path = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
    Ok(path.starts_with("/usr/lib") || path.starts_with("/usr/lib64"))
}

/// Inspect just the ELF64 header and interpreter. The kernel validates the
/// executable and the system linker resolves dependencies within Landlock.
fn uses_system_loader(file: &File) -> io::Result<bool> {
    const PHDR_SIZE: u64 = PROGRAM_HEADER_SIZE as u64;
    const PT_INTERP: u32 = 3;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "expected a native ELF64 worker");
    let mut header = [0; ELF_HEADER_SIZE];
    file.read_exact_at(&mut header, 0)?;
    if &header[..7] != b"\x7fELF\x02\x01\x01"
        || !matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
        || u16::from_le_bytes([header[18], header[19]]) != ELF_MACHINE
        || u64::from(u16::from_le_bytes([header[54], header[55]])) != PHDR_SIZE
    {
        return Err(invalid());
    }
    let offset = u64::from_le_bytes(header[32..40].try_into().expect("eight bytes"));
    let count = u64::from(u16::from_le_bytes([header[56], header[57]]));
    // Linux bounds the program header table to 64 KiB.
    if count == 0 || count * PHDR_SIZE > 65536 || offset.checked_add(count * PHDR_SIZE).is_none() {
        return Err(invalid());
    }
    let mut interpreter = false;
    let mut program = [0; PROGRAM_HEADER_SIZE];
    for index in 0..count {
        file.read_exact_at(&mut program, offset + index * PHDR_SIZE)?;
        if u32::from_le_bytes(program[..4].try_into().expect("four bytes")) != PT_INTERP {
            continue;
        }
        let size = u64::from_le_bytes(program[32..40].try_into().expect("eight bytes"));
        if interpreter || size != (INTERPRETER.len() + 1) as u64 {
            return Err(unsupported_interpreter());
        }
        let offset = u64::from_le_bytes(program[8..16].try_into().expect("eight bytes"));
        let mut name = [0; INTERPRETER.len() + 1];
        file.read_exact_at(&mut name, offset)?;
        if &name[..INTERPRETER.len()] != INTERPRETER.as_bytes() || name[INTERPRETER.len()] != 0 {
            return Err(unsupported_interpreter());
        }
        interpreter = true;
    }
    Ok(interpreter)
}

fn unsupported_interpreter() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("native worker must use the system ELF interpreter {INTERPRETER}"),
    )
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn system_runtime_files_must_be_regular_and_trusted() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(
            system_file(directory.path()).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        let file = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o620))
            .unwrap();
        assert_eq!(
            system_file(file.path()).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        if fstat(file.as_file()).unwrap().st_uid != 0 {
            file.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .unwrap();
            assert_eq!(
                system_file(file.path()).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }

    fn elf(interpreter: Option<&[u8]>) -> File {
        let mut file = tempfile::tempfile().unwrap();
        let mut header = [0; ELF_HEADER_SIZE];
        header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        header[16..18].copy_from_slice(&3_u16.to_le_bytes());
        header[18..20].copy_from_slice(&ELF_MACHINE.to_le_bytes());
        header[32..40].copy_from_slice(&(ELF_HEADER_SIZE as u64).to_le_bytes());
        header[54..56].copy_from_slice(&u16::try_from(PROGRAM_HEADER_SIZE).unwrap().to_le_bytes());
        header[56..58].copy_from_slice(&1_u16.to_le_bytes());
        file.write_all(&header).unwrap();
        let mut program = [0; PROGRAM_HEADER_SIZE];
        if let Some(name) = interpreter {
            program[0] = 3;
            let start = (ELF_HEADER_SIZE + PROGRAM_HEADER_SIZE) as u64;
            program[8..16].copy_from_slice(&start.to_le_bytes());
            program[32..40].copy_from_slice(&(name.len() as u64).to_le_bytes());
            file.write_all(&program).unwrap();
            file.write_all(name).unwrap();
        } else {
            program[0] = 1;
            file.write_all(&program).unwrap();
        }
        file
    }

    #[test]
    fn recognizes_static_elf_and_only_the_exact_system_interpreter() {
        let system = CString::new(INTERPRETER).unwrap();
        assert!(!uses_system_loader(&elf(None)).unwrap());
        assert!(uses_system_loader(&elf(Some(system.as_bytes_with_nul()))).unwrap());
        let wrong_name = vec![b'a'; system.as_bytes_with_nul().len()];
        for name in [b"/tmp/loader\0".as_slice(), &wrong_name] {
            assert_eq!(
                uses_system_loader(&elf(Some(name))).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
    }

    #[test]
    fn rejects_non_elf_and_out_of_bounds_program_headers() {
        let file = elf(None);
        file.write_all_at(b"not ELF", 0).unwrap();
        assert_eq!(
            uses_system_loader(&file).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let file = elf(None);
        file.write_all_at(&u64::MAX.to_le_bytes(), 32).unwrap();
        assert_eq!(
            uses_system_loader(&file).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
