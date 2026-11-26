//! The C allocator's process-wide settings.
//!
//! glibc serves a request from a private mapping only above its mmap
//! threshold, and raises that threshold to the size of each mapped block the
//! program frees, up to 32 MiB. After the reader drops its first decoded page
//! every later page buffer, a few to 24 MiB, comes from a malloc arena
//! instead, and an arena gives freed memory back to the system only from the
//! top of its heap. glibc gives threads that allocate at once separate
//! arenas, up to eight per CPU, so the high-water marks of the decode and
//! upload threads add up in the process's resident set. A fixed threshold
//! keeps every large buffer in its own mapping, which `free` returns to the
//! system at once.

use std::ffi::OsStr;

/// Requests of at least this many bytes get their own mapping. Page buffers
/// and tiles are larger; glyphs, strings and layout stay in the arenas.
pub const MMAP_THRESHOLD: usize = 1 << 20;

/// Fixes glibc's mmap threshold at [`MMAP_THRESHOLD`] unless the user chose
/// one in the environment. Call it first thing in `main`, before threads
/// start allocating.
///
/// Returns whether the threshold was set: `false` when the environment sets
/// it, when more than one thread already exists in the process, where the C
/// library is not glibc, or where glibc rejects the value (32-bit glibc caps
/// the threshold at 512 KiB).
pub fn fix_mmap_threshold() -> bool {
    let chosen = user_chose_threshold(
        std::env::var_os("MALLOC_MMAP_THRESHOLD_").as_deref(),
        std::env::var_os("GLIBC_TUNABLES").as_deref(),
    );
    !chosen && set_threshold()
}

/// Whether `MALLOC_MMAP_THRESHOLD_` or `GLIBC_TUNABLES` already sets the
/// threshold, which then wins over ours.
fn user_chose_threshold(legacy: Option<&OsStr>, tunables: Option<&OsStr>) -> bool {
    legacy.is_some()
        || tunables.is_some_and(|tunables| {
            tunables
                .to_string_lossy()
                .split(':')
                .any(|tunable| tunable.starts_with("glibc.malloc.mmap_threshold="))
        })
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn is_single_threaded() -> bool {
    std::fs::read_dir("/proc/self/task").is_ok_and(|tasks| tasks.take(2).count() == 1)
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn set_threshold() -> bool {
    if !is_single_threaded() {
        return false;
    }
    let threshold = libc::c_int::try_from(MMAP_THRESHOLD).expect("the threshold fits a C int");
    // SAFETY: glibc marks `mallopt` MT-Unsafe (`init const:mallopt`) because it
    // updates global `mp_.mmap_threshold` and `mp_.no_dyn_threshold` without
    // synchronizing against concurrent `_int_free` or other arenas. The check
    // above ensures only the calling thread exists in `/proc/self/task`.
    unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, threshold) == 1 }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn set_threshold() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_threshold_in_the_environment_wins() {
        let tunable = |text: &'static str| Some(OsStr::new(text));
        assert!(!user_chose_threshold(None, None));
        assert!(user_chose_threshold(tunable("131072"), None));
        assert!(user_chose_threshold(
            None,
            tunable("glibc.malloc.mmap_threshold=65536")
        ));
        assert!(user_chose_threshold(
            None,
            tunable("glibc.malloc.arena_max=2:glibc.malloc.mmap_threshold=65536")
        ));
        assert!(!user_chose_threshold(
            None,
            tunable("glibc.malloc.arena_max=2:glibc.malloc.trim_threshold=65536")
        ));
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn multithreaded_calls_leave_the_threshold_alone() {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let _ = rx.recv();
            });
            assert!(!set_threshold());
            assert!(!fix_mmap_threshold());
            drop(tx);
        });
    }
}
