//! Darwin's shared arena and allowlisted launch.

use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io::{self, PipeReader};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::{ffi::OsStrExt, net::UnixStream};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use lt_format_api::transport::Channel;
use lt_format_api::wire::{WORKER_FD, WORKER_FD_ENV};
use memmap2::{Mmap, MmapOptions};
use rustix::process::{Pid, Signal, WaitOptions, kill_process, waitpid};

use super::{ChildProcess, WorkerSpec};

const LIMITS: &str = r#"
ulimit -c 0 || exit 1
if [ "$1" != - ]; then
    ulimit -v "$1" || exit 1
fi
shift
exec "$@"
"#;

/// Beyond its own image and the system libraries, a worker needs two reads
/// to reach `main`: dyld opens the root directory, which shows only its entry
/// names, and Rust's startup asks the page size to place the stack guard.
const PROFILE: &str = r#"
(version 1)
(deny default)
(allow process-exec (literal (param "WORKER")))
(allow file-read* file-map-executable
    (literal (param "WORKER"))
    (subpath "/usr/lib")
    (subpath "/System/Library"))
(allow file-read-data (literal "/"))
(allow sysctl-read (sysctl-name "hw.pagesize_compat"))
(allow ipc-posix-shm-read* ipc-posix-shm-write-data (ipc-posix-name (param "ARENA")))
"#;

pub(super) fn start(spec: &WorkerSpec) -> io::Result<(ChildProcess, Channel, File, Mmap)> {
    let (name, file, map) = arena(spec.arena_bytes)?;
    let (channel, socket) = Channel::host_pair()?;
    let (child, stderr) = spawn(spec, &name, &socket)?;
    Ok((
        ChildProcess::with_stderr(child, Some(stderr)),
        channel,
        file,
        map,
    ))
}

fn arena(bytes: u64) -> io::Result<(String, File, Mmap)> {
    let len = usize::try_from(bytes).map_err(io::Error::other)?;
    if len == 0 || len > isize::MAX as usize {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Darwin limits POSIX shared-memory names to 31 bytes.
    let nonce = getrandom::u64().map_err(io::Error::other)?;
    let name = format!("/leafturn-{nonce:016x}");
    use rustix::shm::{Mode, OFlags};
    let fd = rustix::shm::open(
        &*name,
        OFlags::CREATE | OFlags::EXCL | OFlags::RDWR,
        Mode::RUSR | Mode::WUSR,
    )?;
    rustix::shm::unlink(&*name)?;
    rustix::fs::ftruncate(&fd, bytes)?;
    let file = File::from(fd);
    // SAFETY: XNU permits exactly one successful nonzero ftruncate on a POSIX
    // shared-memory object. The view owns a reference to those backing pages.
    let map = unsafe { MmapOptions::new().len(len).map(&file)? };
    Ok((name, file, map))
}

fn spawn(spec: &WorkerSpec, name: &str, socket: &UnixStream) -> io::Result<(Child, PipeReader)> {
    let program = spec.program.canonicalize()?;
    // Keep the spawn descriptor allowlist and apply limits before the codec
    // enters. Bash's -p disables startup files and imported functions. The
    // program, Seatbelt parameters, and codec arguments stay separate argv.
    let launcher = OsStr::new("/bin/bash");
    let mut argv = vec![
        launcher.to_owned(),
        "-p".into(),
        "-c".into(),
        LIMITS.into(),
        "leafturn-worker".into(),
        spec.memory_bytes
            .map_or_else(|| "-".into(), |bytes| (bytes / 1024).to_string().into()),
    ];
    if spec.confine {
        let mut worker_parameter = OsString::from("WORKER=");
        worker_parameter.push(&program);
        argv.extend([
            OsString::from("/usr/bin/sandbox-exec"),
            OsString::from("-p"),
            OsString::from(PROFILE),
            OsString::from("-D"),
            worker_parameter,
            OsString::from("-D"),
            OsString::from(format!("ARENA={name}")),
        ]);
    }
    argv.push(program.as_os_str().to_owned());
    argv.extend(spec.args.iter().cloned());
    let argv = argv
        .iter()
        .map(|arg| c_string(arg))
        .collect::<io::Result<Vec<_>>>()?;
    let path = c_string(launcher)?;

    let mut env =
        std::collections::BTreeMap::<OsString, OsString>::from_iter(spec.env.iter().cloned());
    env.insert(WORKER_FD_ENV.into(), WORKER_FD.to_string().into());
    let env = env
        .iter()
        .map(|(key, value)| {
            if key.is_empty()
                || key.as_bytes().contains(&b'=')
                || key.as_bytes().starts_with(b"DYLD_")
            {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let mut entry = key.clone();
            entry.push("=");
            entry.push(value);
            c_string(&entry)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let (argv, envp) = (pointers(&argv), pointers(&env));

    let null = File::options().read(true).write(true).open("/dev/null")?;
    let (stderr, writer) = io::pipe()?;
    // Reserve the sources above every destination before registering dup2s.
    let inherited = [null.as_fd(), null.as_fd(), writer.as_fd(), socket.as_fd()]
        .map(|fd| rustix::io::fcntl_dupfd_cloexec(fd, WORKER_FD + 1));
    let [stdin, stdout, diagnostic, connection] = inherited;
    let handles = [stdin?, stdout?, diagnostic?, connection?];
    let mut actions = FileActions::new()?;
    for (target, fd) in [0, 1, 2, WORKER_FD].into_iter().zip(&handles) {
        actions.duplicate(fd, target)?;
    }
    let mut attributes = Attributes::new()?;
    // SAFETY: attributes is initialized. CLOEXEC_DEFAULT preserves only the
    // four file actions, including if another host thread opens an fd now.
    check(unsafe {
        libc::posix_spawnattr_setflags(
            &raw mut attributes.0,
            libc::c_short::try_from(libc::POSIX_SPAWN_CLOEXEC_DEFAULT).expect("spawn flag fits"),
        )
    })?;
    let mut pid = 0;
    // SAFETY: the pointers and NUL-terminated arrays live through spawn, and
    // posix_spawn writes one PID into the supplied slot on success.
    check(unsafe {
        libc::posix_spawn(
            &raw mut pid,
            path.as_ptr(),
            &raw const actions.0,
            &raw const attributes.0,
            argv.as_ptr(),
            envp.as_ptr(),
        )
    })?;
    let pid = Pid::from_raw(pid).expect("successful posix_spawn returns a PID");
    Ok((Child { pid, reaped: false }, stderr))
}

fn c_string(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

fn pointers(items: &[CString]) -> Vec<*mut libc::c_char> {
    items
        .iter()
        .map(|value| value.as_ptr().cast_mut())
        .chain([null_mut()])
        .collect()
}

fn check(errno: libc::c_int) -> io::Result<()> {
    if errno == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(errno))
    }
}

struct FileActions(libc::posix_spawn_file_actions_t);

impl FileActions {
    fn new() -> io::Result<Self> {
        let mut inner = null_mut();
        // SAFETY: init fills the output slot on success.
        check(unsafe { libc::posix_spawn_file_actions_init(&raw mut inner) })?;
        Ok(Self(inner))
    }

    fn duplicate(&mut self, source: &OwnedFd, target: i32) -> io::Result<()> {
        // SAFETY: the underlying list is initialized and the source is live.
        check(unsafe {
            libc::posix_spawn_file_actions_adddup2(&raw mut self.0, source.as_raw_fd(), target)
        })
    }
}

impl Drop for FileActions {
    fn drop(&mut self) {
        // SAFETY: self owns one initialized list.
        unsafe { libc::posix_spawn_file_actions_destroy(&raw mut self.0) };
    }
}

struct Attributes(libc::posix_spawnattr_t);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut inner = null_mut();
        // SAFETY: init fills the output slot on success.
        check(unsafe { libc::posix_spawnattr_init(&raw mut inner) })?;
        Ok(Self(inner))
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: self owns one initialized list.
        unsafe { libc::posix_spawnattr_destroy(&raw mut self.0) };
    }
}

pub(super) struct Child {
    pid: Pid,
    reaped: bool,
}

impl Child {
    pub(super) fn id(&self) -> u32 {
        u32::try_from(self.pid.as_raw_pid()).expect("PIDs are positive")
    }

    pub(super) fn kill(&mut self) -> io::Result<()> {
        if !self.reaped {
            kill_process(self.pid, Signal::KILL)?;
        }
        Ok(())
    }

    pub(super) fn wait(&mut self) -> io::Result<()> {
        while !self.reaped {
            match waitpid(Some(self.pid), WaitOptions::empty()) {
                Ok(status) => self.reaped = status.is_some(),
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    pub(super) fn wait_grace(&mut self, grace: Duration) {
        let deadline = Instant::now() + grace;
        while !self.reaped && Instant::now() < deadline {
            match waitpid(Some(self.pid), WaitOptions::NOHANG) {
                Ok(Some(_)) => self.reaped = true,
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn core_dumps_are_disabled_before_the_worker_entrypoint() {
        let (_, socket) = UnixStream::pair().unwrap();
        let mut spec = WorkerSpec::new("/bin/bash".into());
        spec.confine = false;
        spec.args = ["-p", "-c", "ulimit -Hc >&2"].map(Into::into).into();
        let (mut child, mut stderr) = spawn(&spec, "", &socket).unwrap();
        let mut report = String::new();
        stderr.read_to_string(&mut report).unwrap();
        child.wait().unwrap();
        assert_eq!(report, "0\n");
    }
}
