//! Coverage builds only: keeping and atomically publishing a worker's profile.
//!
//! An instrumented process writes its coverage profile when it exits,
//! opening the file then. A confined worker can open nothing by then, so
//! before confining a coverage build opens a unique `.profraw.part` file
//! inside the profile directory and hands its `FILE*` to the runtime. After
//! LLVM's `atexit` handler finishes writing and flushing through that
//! descriptor, a `.fini_array` destructor verifies the write succeeded,
//! closes the file, and atomically renames it to `.profraw` via `renameat2`
//! with `RENAME_NOREPLACE`. If the worker is killed before or during the
//! write, no partial `.profraw` is ever published. Release and normal test
//! builds compile none of the runtime hooks.

#[cfg(any(coverage, test))]
use std::ffi::CString;
#[cfg(any(coverage, test))]
use std::os::unix::ffi::OsStrExt as _;
#[cfg(any(coverage, test))]
use std::path::{Path, PathBuf};
#[cfg(any(coverage, test))]
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, Ordering};

/// Maximum `EEXIST` retries when staging a unique temporary profile file.
#[cfg(any(coverage, test))]
const MAX_STAGE_ATTEMPTS: u128 = 16;

/// Resolved directory and relative filenames for a staged worker profile.
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
struct StagedNames {
    dir: CString,
    temp_name: CString,
    final_name: CString,
}

/// Resolved profile directory and `%`-free filename prefix.
#[cfg(any(coverage, test))]
fn profile_dir_and_prefix(pattern: &Path) -> Option<(CString, String)> {
    let raw = pattern.as_os_str().as_bytes();
    if raw.is_empty() || raw.ends_with(b"/") {
        return None;
    }
    let name = pattern.file_name()?.to_string_lossy();
    let prefix = match name.find('%') {
        Some(at) => name[..at].to_owned(),
        None => format!("{}-", name.strip_suffix(".profraw").unwrap_or(&name)),
    };
    if prefix.as_bytes().contains(&0) {
        return None;
    }
    let dir = match pattern.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let dir = CString::new(dir.as_os_str().as_bytes()).ok()?;
    Some((dir, prefix))
}

#[cfg(any(coverage, test))]
fn staged_file_names(prefix: &str, pid: u32, nanos: u128) -> (CString, CString) {
    let final_name = format!("{prefix}worker-{pid}-{nanos}.profraw");
    let temp_name = format!("{final_name}.part");
    (
        CString::new(temp_name).expect("prefix contains no interior NUL"),
        CString::new(final_name).expect("prefix contains no interior NUL"),
    )
}

/// Derives the profile directory and `%`-free relative temp/final filenames
/// beside `pattern` (`LLVM_PROFILE_FILE`), sharing its prefix up to the first
/// `%` so `cargo llvm-cov` collects the published `.profraw` and ignores the
/// temporary `.profraw.part`.
#[cfg(test)]
fn profile_names(pattern: &Path, pid: u32, nanos: u128) -> Option<StagedNames> {
    let (dir, prefix) = profile_dir_and_prefix(pattern)?;
    let (temp_name, final_name) = staged_file_names(&prefix, pid, nanos);
    Some(StagedNames {
        dir,
        temp_name,
        final_name,
    })
}

/// An open temporary profile staged for atomic publish on clean exit.
#[cfg(any(coverage, test))]
struct StagedProfile {
    dirfd: libc::c_int,
    file: *mut libc::FILE,
    temp_name: CString,
    final_name: CString,
    owner_pid: u32,
}

#[cfg(any(coverage, test))]
impl StagedProfile {
    /// Closes and unlinks a staged profile that was never handed to LLVM.
    fn abort(self) {
        // SAFETY: `self` exclusively owns `file` and `dirfd`, and `temp_name`
        // is a valid NUL-terminated filename relative to `dirfd`.
        unsafe {
            let _ = libc::fclose(self.file);
            let _ = libc::unlinkat(self.dirfd, self.temp_name.as_ptr(), 0);
            let _ = libc::close(self.dirfd);
        }
    }
}

/// Opens the profile directory (`O_PATH | O_DIRECTORY | O_CLOEXEC`) and a
/// unique temporary `.profraw.part` file inside it.
#[cfg(any(coverage, test))]
fn open_staged(pattern: &Path, pid: u32, nanos: u128) -> Option<StagedProfile> {
    let (dir, prefix) = profile_dir_and_prefix(pattern)?;
    // SAFETY: `dir` is a valid NUL-terminated path.
    let dirfd = unsafe {
        libc::open(
            dir.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if dirfd < 0 {
        return None;
    }
    for attempt in 0..MAX_STAGE_ATTEMPTS {
        let (temp_name, final_name) = staged_file_names(&prefix, pid, nanos.wrapping_add(attempt));
        // SAFETY: `dirfd` is open and `temp_name` is a valid C string.
        let fd = unsafe {
            libc::openat(
                dirfd,
                temp_name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd >= 0 {
            // SAFETY: `fd` is an open writable descriptor; `fdopen` takes ownership
            // on success.
            let file = unsafe { libc::fdopen(fd, c"wb".as_ptr()) };
            if file.is_null() {
                // SAFETY: `fdopen` failed so `fd` and `dirfd` remain ours to close.
                unsafe {
                    let _ = libc::close(fd);
                    let _ = libc::unlinkat(dirfd, temp_name.as_ptr(), 0);
                    let _ = libc::close(dirfd);
                }
                return None;
            }
            return Some(StagedProfile {
                dirfd,
                file,
                temp_name,
                final_name,
                owner_pid: pid,
            });
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
            break;
        }
    }
    // SAFETY: `dirfd` is open and no staged file was kept.
    unsafe {
        let _ = libc::close(dirfd);
    }
    None
}

/// Verifies `file` was flushed without error and holds at least `min_bytes`
/// (> 0), closes `file`, atomically renames `temp_name` to `final_name` within
/// `dirfd` using `RENAME_NOREPLACE`, and closes `dirfd`.
///
/// # Safety
/// `file` must be an open `FILE*` no longer referenced by the profiler runtime,
/// and `dirfd` must be an open directory descriptor owned by the caller.
#[cfg(any(coverage, test))]
unsafe fn publish_file(
    dirfd: libc::c_int,
    file: *mut libc::FILE,
    temp_name: &CString,
    final_name: &CString,
    min_bytes: u64,
) -> bool {
    // SAFETY: caller guarantees `file` and `dirfd` are valid and exclusively owned.
    unsafe {
        let err_before = libc::ferror(file);
        let flush_rc = libc::fflush(file);
        let err_after = libc::ferror(file);
        let fd = libc::fileno(file);
        let size = if fd >= 0 {
            libc::lseek(fd, 0, libc::SEEK_END)
        } else {
            -1
        };
        let close_rc = libc::fclose(file);
        let complete = err_before == 0
            && flush_rc == 0
            && err_after == 0
            && close_rc == 0
            && size > 0
            && u64::try_from(size).is_ok_and(|bytes| bytes >= min_bytes);
        let published = complete
            && u32::try_from(dirfd).is_ok_and(|raw_dir| {
                let dir = libc::c_ulong::from(raw_dir);
                let flags = libc::c_ulong::from(libc::RENAME_NOREPLACE);
                libc::syscall(
                    libc::SYS_renameat2,
                    dir,
                    temp_name.as_ptr(),
                    dir,
                    final_name.as_ptr(),
                    flags,
                ) == 0
            });
        let _ = libc::close(dirfd);
        published
    }
}

/// Claims any staged profile from `state_slot`, detaches it from the profiler
/// runtime, and publishes it when `current_pid` matches `owner_pid`.
///
/// # Safety
/// Any non-null pointer in `state_slot` must have been created by
/// `Box::into_raw(Box::new(StagedProfile { .. }))`, and `detach` must clear the
/// runtime's reference to `staged.file` before it is closed.
#[cfg(any(coverage, test))]
unsafe fn publish_staged(
    state_slot: &AtomicPtr<StagedProfile>,
    dir_fd_slot: &AtomicI32,
    owner_pid_slot: &AtomicU32,
    current_pid: u32,
    detach: impl FnOnce(),
    min_bytes: u64,
) -> bool {
    let ptr = state_slot.swap(std::ptr::null_mut(), Ordering::AcqRel);
    dir_fd_slot.store(-1, Ordering::Release);
    owner_pid_slot.store(0, Ordering::Release);
    if ptr.is_null() {
        return false;
    }
    // SAFETY: `ptr` was uniquely claimed by `swap`.
    let staged = unsafe { Box::from_raw(ptr) };
    if current_pid != staged.owner_pid {
        // Defense-in-depth after fork: never flush or publish the parent's file.
        // SAFETY: `dirfd` is an open descriptor in this child's fd table.
        unsafe {
            let _ = libc::close(staged.dirfd);
        }
        return false;
    }
    detach();
    // SAFETY: `staged` exclusively owns `dirfd` and the now-detached `file`.
    unsafe {
        publish_file(
            staged.dirfd,
            staged.file,
            &staged.temp_name,
            &staged.final_name,
            min_bytes,
        )
    }
}

#[cfg(coverage)]
static STATE: AtomicPtr<StagedProfile> = AtomicPtr::new(std::ptr::null_mut());
#[cfg(coverage)]
static DIR_FD: AtomicI32 = AtomicI32::new(-1);
#[cfg(coverage)]
static OWNER_PID: AtomicU32 = AtomicU32::new(0);

#[cfg(coverage)]
unsafe extern "C" {
    fn __llvm_profile_set_filename(name: *const std::ffi::c_char);
    fn __llvm_profile_set_file_object(
        file: *mut libc::FILE,
        enable_merge: std::ffi::c_int,
    ) -> std::ffi::c_int;
    fn __llvm_profile_get_size_for_buffer() -> u64;
}

/// Returns the borrowed `O_PATH | O_DIRECTORY` descriptor holding this
/// process's staged coverage profile, if [`keep_profile`] opened one in this
/// process.
///
/// The descriptor is owned by this module (callers must not close it) and
/// stays open until process exit (`.fini_array`) or a post-fork child reset.
#[cfg(coverage)]
#[must_use]
pub fn profile_dir_fd() -> Option<std::os::fd::RawFd> {
    if OWNER_PID.load(Ordering::Acquire) != std::process::id() {
        return None;
    }
    let fd = DIR_FD.load(Ordering::Acquire);
    (fd >= 0).then_some(fd)
}

/// Opens this process's staged profile file and hands it to the coverage
/// runtime, once, before the process confines itself. Does nothing outside a
/// coverage build.
pub fn keep_profile() {
    #[cfg(coverage)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(hand_over);
    }
}

#[cfg(coverage)]
extern "C" fn after_fork_child() {
    let ptr = STATE.swap(std::ptr::null_mut(), Ordering::AcqRel);
    DIR_FD.store(-1, Ordering::Release);
    OWNER_PID.store(0, Ordering::Release);
    if !ptr.is_null() {
        // SAFETY: `ptr` was stored via `Box::into_raw` by `hand_over` and is
        // uniquely claimed in this single-threaded post-fork child, so reading
        // `(*ptr).dirfd` is valid. Clearing `ProfileFile` in non-continuous
        // mode writes only two runtime globals (async-signal-safe); do not
        // free or `fclose` after fork.
        unsafe {
            let _ = __llvm_profile_set_file_object(std::ptr::null_mut(), 0);
            let _ = libc::close((*ptr).dirfd);
        }
    }
}

#[cfg(coverage)]
extern "C" fn publish_at_exit() {
    // SAFETY: `.fini_array` runs after LLVM's `atexit` handler has flushed the
    // profile through `ProfileFile`.
    unsafe {
        let _ = publish_staged(
            &STATE,
            &DIR_FD,
            &OWNER_PID,
            std::process::id(),
            || {
                let _ = __llvm_profile_set_file_object(std::ptr::null_mut(), 0);
            },
            __llvm_profile_get_size_for_buffer(),
        );
    }
}

// SAFETY: On Linux ELF, `.fini_array` holds `extern "C" fn()` exit destructors
// invoked by the C runtime after `atexit` handlers complete.
#[cfg(coverage)]
#[used]
#[unsafe(link_section = ".fini_array")]
static PUBLISH_AT_EXIT: extern "C" fn() = publish_at_exit;

#[cfg(coverage)]
fn hand_over() {
    // Ensure the linker extracts the `.fini_array` entry when linking this
    // crate as an `.rlib` under multi-CGU builds.
    std::hint::black_box(&raw const PUBLISH_AT_EXIT);
    let Some(pattern) = std::env::var_os("LLVM_PROFILE_FILE") else {
        return;
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let pid = std::process::id();
    let Some(staged) = open_staged(Path::new(&pattern), pid, nanos) else {
        return;
    };
    // SAFETY: `staged.file` is an open `FILE*` and `staged.temp_name` is a
    // `%`-free relative C string. Only after the runtime accepts the file
    // object do we replace its filename (dropping any merge-pool pattern) and
    // arm `.fini_array` publishing.
    unsafe {
        if __llvm_profile_set_file_object(staged.file, 0) != 0 {
            staged.abort();
            return;
        }
        __llvm_profile_set_filename(staged.temp_name.as_ptr());
        let dirfd = staged.dirfd;
        STATE.store(Box::into_raw(Box::new(staged)), Ordering::Release);
        DIR_FD.store(dirfd, Ordering::Release);
        OWNER_PID.store(pid, Ordering::Release);
        let _ = libc::pthread_atfork(None, None, Some(after_fork_child));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cstr(text: &str) -> CString {
        CString::new(text).unwrap()
    }

    #[test]
    fn a_worker_profile_sits_beside_the_others_under_a_staged_name() {
        let pattern = Path::new("/target/leafturn-%p-%32m.profraw");
        assert_eq!(
            profile_names(pattern, 42, 7),
            Some(StagedNames {
                dir: cstr("/target"),
                temp_name: cstr("leafturn-worker-42-7.profraw.part"),
                final_name: cstr("leafturn-worker-42-7.profraw"),
            })
        );
        assert_ne!(profile_names(pattern, 42, 7), profile_names(pattern, 43, 7));
        assert_eq!(
            profile_names(Path::new("default.profraw"), 1, 2),
            Some(StagedNames {
                dir: cstr("."),
                temp_name: cstr("default-worker-1-2.profraw.part"),
                final_name: cstr("default-worker-1-2.profraw"),
            })
        );
        assert_eq!(
            profile_names(Path::new("/target/%m.profraw"), 1, 2),
            Some(StagedNames {
                dir: cstr("/target"),
                temp_name: cstr("worker-1-2.profraw.part"),
                final_name: cstr("worker-1-2.profraw"),
            })
        );
        assert_eq!(profile_names(Path::new(""), 1, 2), None);
        assert_eq!(profile_names(Path::new("/target/"), 1, 2), None);
        // Running it outside a coverage build changes nothing.
        keep_profile();
    }

    #[test]
    fn open_staged_retries_existing_temp_names_and_handles_missing_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let pattern = dir.path().join("leafturn-%p-%10m.profraw");
        std::fs::write(
            dir.path().join("leafturn-worker-9-100.profraw.part"),
            b"old",
        )
        .unwrap();

        let staged = open_staged(&pattern, 9, 100).expect("retries past EEXIST");
        assert_eq!(staged.temp_name, cstr("leafturn-worker-9-101.profraw.part"));
        assert_eq!(staged.final_name, cstr("leafturn-worker-9-101.profraw"));
        assert!(
            dir.path()
                .join("leafturn-worker-9-101.profraw.part")
                .exists()
        );
        staged.abort();
        assert!(
            !dir.path()
                .join("leafturn-worker-9-101.profraw.part")
                .exists()
        );

        let missing = dir.path().join("no-such-dir/leafturn-%p.profraw");
        assert!(open_staged(&missing, 9, 100).is_none());

        for attempt in 0..MAX_STAGE_ATTEMPTS {
            let path = dir
                .path()
                .join(format!("leafturn-worker-9-{}.profraw.part", 200 + attempt));
            std::fs::write(path, b"occupied").unwrap();
        }
        assert!(open_staged(&pattern, 9, 200).is_none());
    }

    #[test]
    fn publish_file_publishes_only_complete_uncorrupted_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let pattern = dir.path().join("leafturn-%p.profraw");

        // Complete profile is atomically renamed into place.
        let staged = open_staged(&pattern, 10, 1).unwrap();
        let payload = b"complete-profile-payload";
        // SAFETY: `staged.file` is an open writable stream.
        unsafe {
            assert_eq!(
                libc::fwrite(payload.as_ptr().cast(), 1, payload.len(), staged.file),
                payload.len()
            );
            assert!(publish_file(
                staged.dirfd,
                staged.file,
                &staged.temp_name,
                &staged.final_name,
                payload.len() as u64,
            ));
        }
        assert!(
            !dir.path()
                .join("leafturn-worker-10-1.profraw.part")
                .exists()
        );
        assert_eq!(
            std::fs::read(dir.path().join("leafturn-worker-10-1.profraw")).unwrap(),
            payload
        );

        // Truncated profile (< min_bytes) is refused.
        let staged = open_staged(&pattern, 10, 2).unwrap();
        // SAFETY: `staged.file` is open.
        unsafe {
            assert_eq!(libc::fwrite(b"short".as_ptr().cast(), 1, 5, staged.file), 5);
            assert!(!publish_file(
                staged.dirfd,
                staged.file,
                &staged.temp_name,
                &staged.final_name,
                64,
            ));
        }
        assert!(
            dir.path()
                .join("leafturn-worker-10-2.profraw.part")
                .exists()
        );
        assert!(!dir.path().join("leafturn-worker-10-2.profraw").exists());

        // Empty profile is refused even with min_bytes == 0.
        let staged = open_staged(&pattern, 10, 3).unwrap();
        // SAFETY: `staged.file` is open.
        unsafe {
            assert!(!publish_file(
                staged.dirfd,
                staged.file,
                &staged.temp_name,
                &staged.final_name,
                0,
            ));
        }
        assert!(!dir.path().join("leafturn-worker-10-3.profraw").exists());

        // Stream with ferror set (e.g. failed write to a read-only fd) is refused.
        let staged = open_staged(&pattern, 10, 4).unwrap();
        let ro_path = dir.path().join("leafturn-worker-10-4.profraw.part");
        // SAFETY: replace `staged.file` with a read-only stream on the same path,
        // write data first, then trigger ferror via a write attempt on the read-only stream.
        unsafe {
            let _ = libc::fclose(staged.file);
            std::fs::write(&ro_path, payload).unwrap();
            let ro_c = CString::new(ro_path.as_os_str().as_bytes()).unwrap();
            let ro_file = libc::fopen(ro_c.as_ptr(), c"rbe".as_ptr());
            assert!(!ro_file.is_null());
            let _ = libc::fputc(i32::from(b'x'), ro_file);
            assert_ne!(libc::ferror(ro_file), 0);
            assert!(!publish_file(
                staged.dirfd,
                ro_file,
                &staged.temp_name,
                &staged.final_name,
                payload.len() as u64,
            ));
        }
        assert!(!dir.path().join("leafturn-worker-10-4.profraw").exists());

        // Existing destination is never overwritten (`RENAME_NOREPLACE`).
        let staged = open_staged(&pattern, 10, 5).unwrap();
        let existing = dir.path().join("leafturn-worker-10-5.profraw");
        std::fs::write(&existing, b"keep-existing").unwrap();
        // SAFETY: `staged.file` is open.
        unsafe {
            assert_eq!(
                libc::fwrite(payload.as_ptr().cast(), 1, payload.len(), staged.file),
                payload.len()
            );
            assert!(!publish_file(
                staged.dirfd,
                staged.file,
                &staged.temp_name,
                &staged.final_name,
                payload.len() as u64,
            ));
        }
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep-existing");
    }

    #[test]
    fn publish_staged_respects_empty_slot_owner_pid_and_detach() {
        let dir = tempfile::tempdir().unwrap();
        let pattern = dir.path().join("leafturn-%p.profraw");
        let slot = AtomicPtr::new(std::ptr::null_mut());
        let dir_slot = AtomicI32::new(-1);
        let pid_slot = AtomicU32::new(0);

        // Empty slot is a no-op.
        // SAFETY: slot is null.
        unsafe {
            assert!(!publish_staged(&slot, &dir_slot, &pid_slot, 77, || {}, 1));
        }

        // Mismatched PID skips flush/publish and leaves the file unpublished.
        let staged = open_staged(&pattern, 77, 1).unwrap();
        let file = staged.file;
        let dirfd = staged.dirfd;
        slot.store(Box::into_raw(Box::new(staged)), Ordering::Release);
        dir_slot.store(dirfd, Ordering::Release);
        pid_slot.store(77, Ordering::Release);
        let mut detached = false;
        // SAFETY: slot holds a valid boxed StagedProfile.
        unsafe {
            assert!(!publish_staged(
                &slot,
                &dir_slot,
                &pid_slot,
                88,
                || detached = true,
                1,
            ));
            let _ = libc::fclose(file);
        }
        assert!(!detached);
        assert_eq!(dir_slot.load(Ordering::Acquire), -1);
        assert_eq!(pid_slot.load(Ordering::Acquire), 0);
        assert!(!dir.path().join("leafturn-worker-77-1.profraw").exists());

        // Matching PID detaches and publishes the complete staged file.
        let staged = open_staged(&pattern, 77, 2).unwrap();
        let dirfd = staged.dirfd;
        // SAFETY: `staged.file` is open.
        unsafe {
            assert_eq!(
                libc::fwrite(b"valid-data".as_ptr().cast(), 1, 10, staged.file),
                10
            );
        }
        slot.store(Box::into_raw(Box::new(staged)), Ordering::Release);
        dir_slot.store(dirfd, Ordering::Release);
        pid_slot.store(77, Ordering::Release);
        // SAFETY: slot holds a valid boxed StagedProfile.
        unsafe {
            assert!(publish_staged(
                &slot,
                &dir_slot,
                &pid_slot,
                77,
                || detached = true,
                10,
            ));
        }
        assert!(detached);
        assert_eq!(
            std::fs::read(dir.path().join("leafturn-worker-77-2.profraw")).unwrap(),
            b"valid-data"
        );
    }
}
