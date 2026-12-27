//! Windows process isolation for bundled workers. A restricted token and a
//! job constrain the child, but do not provide AppContainer's network boundary.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io::{self, PipeReader, Write};
use std::mem::size_of;
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;

use lt_format_api::transport::{Arena, Channel, WORKER_BOOTSTRAP_ENV};
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, IsTokenRestricted, LUA_TOKEN,
    SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
    WRITE_RESTRICTED, WinRestrictedCodeSid,
};
use windows_sys::Win32::Storage::FileSystem::FILE_GENERIC_READ;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, DETACHED_PROCESS,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, INFINITE,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

use super::{ChildProcess, WorkerSpec};

pub(super) fn start(spec: &WorkerSpec) -> io::Result<(ChildProcess, Channel, OwnedHandle, Arena)> {
    let (arena_handle, arena) =
        Arena::create(usize::try_from(spec.arena_bytes).map_err(io::Error::other)?)?;
    let (server, client) = Channel::pair()?;
    let (reader, mut bootstrap) = io::pipe()?;
    let (mut child, stderr) = spawn(spec, reader.as_handle())?;
    drop(reader);
    let channel = (|| {
        // Only the bootstrap reader is inheritable. The actual client
        // endpoint stays private even while other host threads spawn.
        let mut remote = null_mut();
        // SAFETY: both processes and the source endpoint are still live.
        check(unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                client.as_raw_handle(),
                child.process.as_raw_handle(),
                &raw mut remote,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        })?;
        // The single handle number fits in an empty pipe. It is meaningful
        // only in this worker, which receives the sole remote connection.
        bootstrap.write_all(&(remote as usize as u64).to_le_bytes())?;
        let peer = duplicate(child.process.as_handle(), false, None)?;
        Channel::host(server, peer)
    })();
    match channel {
        Ok(channel) => Ok((
            ChildProcess::with_stderr(child, Some(stderr)),
            channel,
            arena_handle,
            arena,
        )),
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(error)
        }
    }
}

pub(super) fn read_only(file: BorrowedHandle<'_>) -> io::Result<OwnedHandle> {
    // Duplicating the granted file works even if it was opened exclusively.
    // Both sides use explicit offsets, since the duplicate shares its cursor.
    duplicate(file, false, Some(FILE_GENERIC_READ))
}

fn spawn(spec: &WorkerSpec, bootstrap: BorrowedHandle<'_>) -> io::Result<(Child, PipeReader)> {
    let program = std::path::absolute(&spec.program)?;
    let program_wide = nul_terminated(program.as_os_str())?;
    let mut command = command_line(&program, &spec.args)?;
    let job = job(spec.memory_bytes)?;
    let token = restricted_token()?;
    let null_device = File::options().read(true).write(true).open("NUL")?;
    let (stderr, writer) = io::pipe()?;
    let null_device = duplicate(null_device.as_handle(), true, None)?;
    let diagnostic = duplicate(writer.as_handle(), true, None)?;
    let bootstrap = duplicate(bootstrap, true, None)?;
    let env = environment(&spec.env, bootstrap.as_raw_handle() as usize)?;
    let inherited = [
        null_device.as_raw_handle(),
        diagnostic.as_raw_handle(),
        bootstrap.as_raw_handle(),
    ];
    let jobs = [job.as_raw_handle()];
    // PROCESS_CREATION_MITIGATION_POLICY_WIN32K_SYSTEM_CALL_DISABLE_ALWAYS_ON.
    // Job UI limits prevent nested job assignment. Set the UI boundary on
    // the worker itself so launch can also work inside an existing job.
    let no_win32k = 1_u64 << 28;
    let mut attrs = Attributes::new()?;
    // SAFETY: the values remain live and unchanged until attrs is destroyed;
    // the handles are owned by this scope and the handle list is exhaustive.
    unsafe {
        attrs.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited)?;
        attrs.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
        attrs.set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, &no_win32k)?;
    }
    let mut startup = STARTUPINFOEXW {
        lpAttributeList: attrs.ptr(),
        ..STARTUPINFOEXW::default()
    };
    startup.StartupInfo.cb =
        u32::try_from(size_of::<STARTUPINFOEXW>()).expect("small Win32 struct");
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = inherited[0];
    startup.StartupInfo.hStdOutput = inherited[0];
    startup.StartupInfo.hStdError = inherited[1];
    let mut result = PROCESS_INFORMATION::default();
    // SAFETY: all pointers refer to live storage with the layouts required by
    // CreateProcessAsUserW. DETACHED_PROCESS gives the worker no console: a
    // hidden one needs win32k, so a console program would die before main.
    // Job assignment is part of process creation, before
    // any worker code runs. The restricted primary token derives from ours.
    check(unsafe {
        CreateProcessAsUserW(
            token.as_raw_handle(),
            program_wide.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            1,
            DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            env.as_ptr().cast(),
            null(),
            &raw const startup.StartupInfo,
            &raw mut result,
        )
    })?;
    // SAFETY: creation succeeded and returned two freshly owned handles.
    let (process, _thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(result.hProcess),
            OwnedHandle::from_raw_handle(result.hThread),
        )
    };
    Ok((
        Child {
            process,
            _job: job,
            pid: result.dwProcessId,
        },
        stderr,
    ))
}

fn restricted_token() -> io::Result<OwnedHandle> {
    let mut source = null_mut();
    // SAFETY: OpenProcessToken writes to source on success.
    check(unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY,
            &raw mut source,
        )
    })?;
    let source = own(source)?;
    let mut sid = [0_u32; (SECURITY_MAX_SID_SIZE as usize).div_ceil(4)];
    let mut len = SECURITY_MAX_SID_SIZE;
    let mut token = null_mut();
    // SAFETY: the SID buffer is aligned and the output slots are writable.
    unsafe {
        check(CreateWellKnownSid(
            WinRestrictedCodeSid,
            null_mut(),
            sid.as_mut_ptr().cast(),
            &raw mut len,
        ))?;
        let restricted = SID_AND_ATTRIBUTES {
            Sid: sid.as_mut_ptr().cast(),
            Attributes: 0,
        };
        check(CreateRestrictedToken(
            source.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED,
            0,
            null(),
            0,
            null(),
            1,
            &raw const restricted,
            &raw mut token,
        ))?;
    }
    let token = own(token)?;
    // SAFETY: token is a live handle with query access.
    if unsafe { IsTokenRestricted(token.as_raw_handle()) } == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "worker token has no restricting SID",
        ));
    }
    Ok(token)
}

fn job(memory: Option<u64>) -> io::Result<OwnedHandle> {
    // SAFETY: an unnamed, non-inheritable job with default security.
    let job = own(unsafe { CreateJobObjectW(null(), null()) })?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
    limits.BasicLimitInformation.ActiveProcessLimit = 1;
    if let Some(bytes) = memory {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.ProcessMemoryLimit = usize::try_from(bytes).map_err(io::Error::other)?;
    }
    // SAFETY: the handle and fully initialized limit structure match the
    // job object information class.
    check(unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                .expect("small Win32 struct"),
        )
    })?;
    Ok(job)
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut size = 0;
        // SAFETY: null first argument queries the storage requirements.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 3, 0, &raw mut size) };
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0; size.div_ceil(size_of::<usize>())];
        // SAFETY: storage has the alignment and capacity of the attribute list.
        check(unsafe {
            InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 3, 0, &raw mut size)
        })?;
        Ok(Self(storage))
    }

    fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    unsafe fn set<T>(&mut self, key: u32, value: &T) -> io::Result<()> {
        // SAFETY: the caller supplies the value type required by the key and
        // keeps it alive for the attribute list's lifetime.
        check(unsafe {
            UpdateProcThreadAttribute(
                self.ptr(),
                0,
                key as usize,
                std::ptr::from_ref(value).cast::<c_void>(),
                size_of::<T>(),
                null_mut(),
                null(),
            )
        })
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: self owns the initialized list and backing allocation.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) };
    }
}

fn duplicate(
    handle: BorrowedHandle<'_>,
    inherit: bool,
    access: Option<u32>,
) -> io::Result<OwnedHandle> {
    let mut copy = null_mut();
    // SAFETY: handle and the current process are live and copy is writable.
    unsafe {
        let me = GetCurrentProcess();
        check(DuplicateHandle(
            me,
            handle.as_raw_handle(),
            me,
            &raw mut copy,
            access.unwrap_or_default(),
            i32::from(inherit),
            if access.is_some() {
                0
            } else {
                DUPLICATE_SAME_ACCESS
            },
        ))?;
    }
    own(copy)
}

fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: callers pass a handle just acquired from Win32.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn nul_terminated(value: &OsStr) -> io::Result<Vec<u16>> {
    let value: Vec<_> = value.encode_wide().collect();
    if value.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(value.into_iter().chain([0]).collect())
}

fn command_line(program: &Path, args: &[OsString]) -> io::Result<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    let mut command = Vec::new();
    for arg in std::iter::once(program.as_os_str()).chain(args.iter().map(OsString::as_os_str)) {
        if !command.is_empty() {
            command.push(u16::from(b' '));
        }
        command.push(QUOTE);
        let mut slashes = 0;
        for unit in arg.encode_wide() {
            if unit == 0 {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            if unit == SLASH {
                slashes += 1;
                continue;
            }
            command.extend(std::iter::repeat_n(
                SLASH,
                if unit == QUOTE {
                    2 * slashes + 1
                } else {
                    slashes
                },
            ));
            slashes = 0;
            command.push(unit);
        }
        command.extend(std::iter::repeat_n(SLASH, 2 * slashes));
        command.push(QUOTE);
    }
    command.push(0);
    Ok(command)
}

fn environment(explicit: &[(OsString, OsString)], bootstrap: usize) -> io::Result<Vec<u16>> {
    let mut vars = BTreeMap::new();
    for (key, value) in explicit {
        let key = key
            .to_str()
            .filter(|key| !key.is_empty() && key.is_ascii() && !key.contains('='))
            .ok_or(io::ErrorKind::InvalidInput)?;
        vars.insert(key.to_ascii_uppercase(), value.clone());
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        vars.insert("SYSTEMROOT".into(), root);
    }
    vars.insert(WORKER_BOOTSTRAP_ENV.into(), bootstrap.to_string().into());
    let mut env = Vec::new();
    for (key, value) in vars {
        env.extend(key.encode_utf16());
        env.push(u16::from(b'='));
        env.extend(nul_terminated(&value)?);
    }
    env.push(0);
    Ok(env)
}

pub(super) struct Child {
    process: OwnedHandle,
    _job: OwnedHandle,
    pid: u32,
}

impl Child {
    pub(super) const fn id(&self) -> u32 {
        self.pid
    }

    pub(super) fn kill(&mut self) -> io::Result<()> {
        // SAFETY: self owns a live handle to this process.
        check(unsafe { TerminateProcess(self.process.as_raw_handle(), 1) })
    }

    pub(super) fn wait(&mut self) -> io::Result<()> {
        // SAFETY: self owns a live handle to this process.
        let result = unsafe { WaitForSingleObject(self.process.as_raw_handle(), INFINITE) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn wait_grace(&mut self, grace: Duration) {
        // SAFETY: self owns a live handle to this process.
        unsafe {
            WaitForSingleObject(
                self.process.as_raw_handle(),
                u32::try_from(grace.as_millis()).expect("short grace"),
            )
        };
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, Write};

    use super::*;

    #[test]
    fn an_exclusive_source_handle_can_be_duplicated_for_reading() {
        // tempfile opens an unnamed-on-close file with Windows share mode 0.
        let mut source = tempfile::tempfile().unwrap();
        source.write_all(b"fixture").unwrap();
        let mut grant = File::from(read_only(source.as_handle()).unwrap());
        grant.rewind().unwrap();
        let mut bytes = Vec::new();
        grant.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"fixture");
        assert!(grant.write_all(b"not granted").is_err());
    }
}
