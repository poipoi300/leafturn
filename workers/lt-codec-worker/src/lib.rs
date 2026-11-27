//! Process-side hosting for native codecs and Wasmtime providers.
//! May use lt-format-api and codec or runtime bindings.
//!
//! A worker binary is one line: `lt_codec_worker::run(MyProvider::default())`.
//! The supervisor in `lt-format-host` starts it with the connection on
//! descriptor `lt_format_api::wire::WORKER_FD`, sends a hello carrying the shared output
//! arena, and the worker confines itself before serving `lt:format` calls.
//! Linux only for now: macOS and Windows confinement are design-only
//! (PLAN §6.3, spike D report).

#[cfg(target_os = "linux")]
mod confine;
#[cfg(target_os = "linux")]
mod coverage;
#[cfg(target_os = "linux")]
mod serve;

#[cfg(target_os = "linux")]
pub use confine::{Allowances, confine, confine_with};
#[cfg(target_os = "linux")]
pub use serve::{handshake, run, serve, single_threaded};
