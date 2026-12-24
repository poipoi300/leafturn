//! Integration tests for `conformance`.

mod epub;
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod native_sandbox;
#[cfg(target_os = "linux")]
mod pdf;
mod plugins;
mod wasm;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod worker;
