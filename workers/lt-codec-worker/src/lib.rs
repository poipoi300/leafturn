//! Process-side hosting for native codecs and Wasmtime providers.
//! May use lt-format-api and codec or runtime bindings.
//!
//! A worker binary is one line: `lt_codec_worker::run(MyProvider::default())`.
//! The supervisor in `lt-format-host` starts it with the connection on
//! descriptor `lt_format_api::wire::WORKER_FD`, sends a hello carrying the shared output
//! arena, and the worker confines itself before serving `lt:format` calls.
//! On macOS and Windows the host configures isolation before launching bundled
//! workers. Linux retains its worker-side sandbox for trusted bundled codecs.

#[cfg(target_os = "linux")]
mod confine;
#[cfg(target_os = "linux")]
mod coverage;
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod pre_exec;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod serve;

#[cfg(target_os = "linux")]
pub use confine::{Allowances, Confined, confine, confine_with};
#[cfg(target_os = "linux")]
pub use coverage::keep_profile;
#[cfg(all(target_os = "linux", coverage))]
pub use coverage::profile_dir_fd;
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use pre_exec::{ExecConfinement, SEALED_EXEC_FLAGS};
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub use serve::run;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use serve::{handshake, serve};
#[cfg(target_os = "linux")]
pub use serve::{run_confined_payload, single_threaded};
