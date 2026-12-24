//! Integration tests for `lt-format-host`.

mod adjacent;
mod animation;
mod book;
mod deep_stills;
mod nested_books;
#[cfg(all(target_os = "linux", feature = "pulse", feature = "testing"))]
mod pulse_audio;
mod stills;
#[path = "../../../../fixtures/large-stills/tiled_tiff.rs"]
mod tiled_fixture;
#[cfg(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod wasm_helper;
#[cfg(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod wasm_plugins;
mod zip_books;
mod zip_recovery;
