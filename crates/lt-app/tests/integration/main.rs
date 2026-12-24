//! Integration tests for `lt-app`.

#[cfg(target_os = "linux")]
mod idle_threads;
mod import_cli;
mod library_cli;
mod media_probe;
mod plugins_cli;
mod render_probe;
mod startup;
#[cfg(windows)]
mod windows_alert;
#[cfg(target_os = "linux")]
mod x11;
