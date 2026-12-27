//! The fault-injection provider as a native worker.

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn main() -> std::process::ExitCode {
    if let Some(directory) = std::env::var_os("LT_FAULT_WORKER_RESTART_GATE") {
        let directory = std::path::PathBuf::from(directory);
        match std::fs::File::create_new(directory.join("first")) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if directory.join("fail-next").exists() {
                    std::fs::remove_file(directory.join("fail-next")).unwrap();
                    return std::process::ExitCode::FAILURE;
                }
                std::fs::write(directory.join("starting"), []).unwrap();
                while !directory.join("release").is_file() {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            Err(error) => panic!("restart gate: {error}"),
        }
    }
    lt_codec_worker::run(lt_fault::FaultProvider::default())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn main() {
    eprintln!("native worker transport is unavailable on this platform");
    std::process::exit(2);
}
