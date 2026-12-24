//! Integration tests for `d-provider-boundary`.

#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod confined_wasm;
#[cfg(target_os = "linux")]
mod run;
