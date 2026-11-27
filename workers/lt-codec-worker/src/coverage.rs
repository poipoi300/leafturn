//! Coverage builds only: keeping a confined worker's profile.
//!
//! An instrumented process writes its coverage profile when it exits,
//! opening the file then. A confined worker can open nothing by then, so
//! the runtime printed "Failed to write file" to the worker's stderr and
//! the worker's coverage was lost. Before confining, a coverage build opens
//! a profile file of its own and hands it to the runtime, which then writes
//! through that descriptor. Release and test builds compile none of it.

#[cfg(any(coverage, test))]
use std::path::{Path, PathBuf};

/// Where a confined process writes its profile: beside the files named by
/// `pattern` (`LLVM_PROFILE_FILE`), sharing their prefix up to the first
/// `%` so the coverage tool collects it, and unique to `pid` and `nanos`
/// so no two workers share a file and none needs merging.
#[cfg(any(coverage, test))]
fn profile_path(pattern: &Path, pid: u32, nanos: u128) -> PathBuf {
    let name = pattern
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let prefix = match name.find('%') {
        Some(at) => name[..at].to_owned(),
        None => format!("{}-", name.strip_suffix(".profraw").unwrap_or(&name)),
    };
    pattern.with_file_name(format!("{prefix}worker-{pid}-{nanos}.profraw"))
}

/// Opens this process's profile file and hands it to the coverage runtime,
/// once, before the process confines itself. Does nothing outside a
/// coverage build.
pub(crate) fn keep_profile() {
    #[cfg(coverage)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(hand_over);
    }
}

#[cfg(coverage)]
fn hand_over() {
    use std::ffi::{CString, c_char, c_int};
    use std::os::unix::ffi::OsStrExt as _;

    // The profiler runtime linked into every instrumented binary.
    unsafe extern "C" {
        fn __llvm_profile_set_filename(name: *const c_char);
        fn __llvm_profile_set_file_object(file: *mut libc::FILE, enable_merge: c_int) -> c_int;
    }

    let Some(pattern) = std::env::var_os("LLVM_PROFILE_FILE") else {
        return;
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let path = profile_path(Path::new(&pattern), std::process::id(), nanos);
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    // SAFETY: both pointers are valid C strings for the calls. Opening with
    // `e` sets `O_CLOEXEC` (supported by glibc and musl on Linux). Only after
    // `fopen` succeeds do we replace the runtime's filename (dropping any
    // merge-pool pattern it would otherwise open and lock at exit) and hand
    // over the file object; if the runtime rejects it, we close it ourselves.
    unsafe {
        let file = libc::fopen(path.as_ptr(), c"wbe".as_ptr());
        if !file.is_null() {
            __llvm_profile_set_filename(path.as_ptr());
            if __llvm_profile_set_file_object(file, 0) != 0 {
                let _ = libc::fclose(file);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_profile_sits_beside_the_others_under_its_own_name() {
        let pattern = Path::new("/target/leafturn-%p-%32m.profraw");
        assert_eq!(
            profile_path(pattern, 42, 7),
            Path::new("/target/leafturn-worker-42-7.profraw")
        );
        assert_ne!(profile_path(pattern, 42, 7), profile_path(pattern, 43, 7));
        assert_eq!(
            profile_path(Path::new("default.profraw"), 1, 2),
            Path::new("default-worker-1-2.profraw")
        );
        assert_eq!(
            profile_path(Path::new("/target/%m.profraw"), 1, 2),
            Path::new("/target/worker-1-2.profraw")
        );
        // Running it outside a coverage build changes nothing.
        keep_profile();
    }
}
