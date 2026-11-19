//! Process-side hosting for native codecs and Wasmtime providers.
//! May use lt-format-api and codec or runtime bindings.
//!
//! A worker binary is one line: `lt_codec_worker::run(MyProvider::default())`.
//! The supervisor in `lt-format-host` starts it with the connection on
//! descriptor [`WORKER_FD`], sends a hello carrying the shared output
//! arena, and the worker confines itself before serving `lt:format` calls.
//! Linux only for now: macOS and Windows confinement are design-only
//! (PLAN §6.3, spike D report).

#[cfg(target_os = "linux")]
mod confine;
#[cfg(target_os = "linux")]
mod serve;

#[cfg(target_os = "linux")]
pub use confine::confine;
#[cfg(target_os = "linux")]
pub use serve::{handshake, run, serve};

/// The descriptor number the supervisor places the connection on.
pub const WORKER_FD: i32 = 3;

/// The environment variable naming [`WORKER_FD`] for the worker.
pub const WORKER_FD_ENV: &str = "LT_WORKER_FD";
