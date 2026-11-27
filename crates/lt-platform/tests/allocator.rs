//! The fixed mmap threshold, observed through glibc's own counters. Uses a
//! custom `harness = false` entry point so `fix_mmap_threshold` runs from a
//! genuinely single-threaded `main` before any worker threads exist.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
const TEST_NAME: &str = "freed_page_buffers_do_not_move_later_ones_into_the_heap";
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
const TEST_NAME: &str = "other_allocators_are_left_alone";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ignored = args.iter().any(|arg| arg == "--ignored");
    if args.iter().any(|arg| arg == "--list") {
        if !ignored {
            println!("{TEST_NAME}: test");
        }
        return;
    }
    if ignored {
        return;
    }
    let exact = args.iter().any(|arg| arg == "--exact");
    let matches_pattern = |pattern: &str| {
        if exact {
            pattern == TEST_NAME
        } else {
            TEST_NAME.contains(pattern)
        }
    };
    let mut filters = Vec::new();
    let mut skipped = false;
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        if arg == "--skip" {
            if let Some(pattern) = iter.next() {
                skipped |= matches_pattern(pattern);
            }
        } else if let Some(pattern) = arg.strip_prefix("--skip=") {
            skipped |= matches_pattern(pattern);
        } else if matches!(
            arg,
            "--format" | "--color" | "--logfile" | "--test-threads" | "--shuffle-seed" | "-Z"
        ) {
            let _ = iter.next();
        } else if !arg.starts_with('-') {
            filters.push(arg);
        }
    }
    if skipped || (!filters.is_empty() && !filters.into_iter().any(matches_pattern)) {
        return;
    }
    run();
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn run() {
    use std::hint::black_box;
    use std::process::Command;

    use lt_platform::allocator::{MMAP_THRESHOLD, fix_mmap_threshold};

    const MALLOC_ENV: [&str; 3] = [
        "MALLOC_MMAP_THRESHOLD_",
        "MALLOC_MMAP_MAX_",
        "GLIBC_TUNABLES",
    ];
    if MALLOC_ENV.iter().any(|var| std::env::var_os(var).is_some()) {
        let exe = std::env::current_exe().expect("test binary path");
        let mut command = Command::new(exe);
        command.args(std::env::args_os().skip(1));
        for var in MALLOC_ENV {
            command.env_remove(var);
        }
        let status = command.status().expect("re-exec allocator test");
        assert!(status.success(), "scrubbed allocator test failed: {status}");
        return;
    }

    /// Bytes glibc currently holds in mapped blocks.
    fn mapped_bytes() -> usize {
        // SAFETY: `mallinfo2` only reads allocator statistics.
        unsafe { libc::mallinfo2() }.hblkhd
    }

    /// Whether a page-sized buffer gets its own mapping while it is alive.
    fn page_buffer_is_mapped() -> bool {
        let before = mapped_bytes();
        let page = black_box(vec![1_u8; 4 * MMAP_THRESHOLD]);
        let mapped = mapped_bytes() >= before + page.len();
        drop(page);
        mapped
    }

    // glibc's default raises its threshold to the size of each mapped block
    // the program frees, so the second buffer here would come from the heap
    // and stay resident after it is dropped.
    assert!(
        fix_mmap_threshold(),
        "the environment set its own threshold, more than one thread exists, or glibc rejected 1 MiB"
    );
    assert!(page_buffer_is_mapped());
    assert!(page_buffer_is_mapped());
    assert!(page_buffer_is_mapped());
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn run() {
    assert!(!lt_platform::allocator::fix_mmap_threshold());
}
