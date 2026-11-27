//! Hold the reader's dependency graph to a `blocking` pool that lets its idle
//! threads exit.
//!
//! zbus starts the pool at startup for the D-Bus connections GPUI's Linux
//! platform opens (power, portal and accessibility), and oo7 and async-fs
//! can start it too. With `blocking` 1.7.0 each of its threads stays alive
//! and wakes every 500 ms for the life of the process (smol-rs/blocking#83),
//! which breaks the reader's "no wakeups at rest" budget. The pool names its
//! threads `blocking-N`, so this counts them through `/proc/self/task`, which
//! only Linux has.

#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

/// Threads of this process the `blocking` pool started.
fn pool_threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .expect("list this process's threads")
        .filter_map(Result::ok)
        .filter_map(|task| std::fs::read_to_string(task.path().join("comm")).ok())
        .filter(|name| name.starts_with("blocking-"))
        .count()
}

#[test]
fn idle_blocking_pool_threads_exit() {
    // Several overlapping jobs, so the pool grows past one thread the way
    // a burst of D-Bus handshakes and file opens grows it at startup.
    let jobs: Vec<_> = (0..8)
        .map(|_| {
            blocking::unblock(|| {
                std::thread::sleep(Duration::from_millis(20));
                pool_threads()
            })
        })
        .collect();
    let busy = jobs
        .into_iter()
        .map(pollster::block_on)
        .max()
        .expect("eight jobs ran");
    assert!(busy >= 1, "the jobs ran on the blocking pool");

    // An idle thread gives up after 500 ms without work; allow for a loaded
    // machine. Under 1.7.0 the count never drops.
    let deadline = Instant::now() + Duration::from_secs(10);
    while pool_threads() > 0 {
        assert!(
            Instant::now() < deadline,
            "{} idle blocking-N threads still alive 10 s after their last job",
            pool_threads()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
