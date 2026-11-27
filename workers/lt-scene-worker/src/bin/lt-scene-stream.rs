//! `lt:stream@1` entry point for glTF scenes.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    lt_scene_worker::stream_main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("the scene worker is Linux-only");
    std::process::exit(2);
}
