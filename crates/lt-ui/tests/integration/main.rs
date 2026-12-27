//! Integration tests for `lt-ui`.

#[cfg(target_os = "linux")]
mod media_probe_headless;
mod page_headless;
mod probe_headless;
#[cfg(target_os = "linux")]
mod seams;
