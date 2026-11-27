//! Hostile stream worker used to prove the tick-less frame kill.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    lt_scene_worker::fault_main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("the scene worker is Linux-only");
    std::process::exit(2);
}
