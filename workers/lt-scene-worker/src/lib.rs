//! Offscreen glTF scene worker.
//!
//! Two binaries speak the two sockets. `lt-scene-worker` serves `lt:format`
//! (probe, still preview, bounds). `lt-scene-stream` serves `lt:stream@1` and
//! emits a frame only after a host `Tick`. Neither opens a window or an audio
//! device. External buffers arrive as granted descriptors.
//!
//! Linux only, like the other native workers. Under seccomp confinement the
//! shared allow-list omits `ioctl`, so confined workers render with the
//! deterministic CPU rasterizer while staying single-threaded before
//! confinement. `LT_SCENE_CPU` skips device creation when unconfined, and
//! unconfined runs render offscreen with `wgpu` when an adapter exists.

#[cfg(target_os = "linux")]
mod document;
#[cfg(target_os = "linux")]
mod fixture;
#[cfg(target_os = "linux")]
mod format;
#[cfg(target_os = "linux")]
mod gpu;
#[cfg(target_os = "linux")]
mod io;
#[cfg(target_os = "linux")]
mod math;
#[cfg(target_os = "linux")]
mod parse;
#[cfg(target_os = "linux")]
mod raster;
#[cfg(target_os = "linux")]
mod stream;

#[cfg(target_os = "linux")]
pub use document::{description, info, output_size, probe};
#[cfg(target_os = "linux")]
pub use fixture::{
    cube_bin, cube_data_uri_gltf, cube_glb, cube_gltf, cube_gltf_with_image_uri,
    cube_gltf_with_uri, cyclic_glb, diamond_dag_glb, glb, huge_scale_glb, indexed_triangle_glb,
    nan_glb, with_generator,
};
#[cfg(target_os = "linux")]
pub use format::main as format_main;
#[cfg(target_os = "linux")]
pub use gpu::{Gpu, Renderer};
#[cfg(target_os = "linux")]
pub use parse::{
    FAULT_CRASH, FILE_CAP, Fault, MAX_BUFFER_COUNT, MAX_BUFFERS, MAX_INDICES, MAX_JSON, MAX_MESHES,
    MAX_NODES, MAX_TEXTURES, MAX_TRIANGLES, MAX_VERTICES, PREVIEW_EDGE, Scene, Triangle, parse,
};
#[cfg(target_os = "linux")]
pub use raster::{BACKGROUND, Camera, render};
#[cfg(target_os = "linux")]
pub use stream::main as stream_main;

/// Speaks enough of `lt:stream@1` to bind, then emits a frame with no tick.
#[cfg(target_os = "linux")]
pub fn fault_main() -> std::process::ExitCode {
    fault::main()
}

#[cfg(target_os = "linux")]
mod fault;
