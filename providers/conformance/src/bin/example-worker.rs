//! A third-party native plugin's worker, for the plugin manager's tests.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    lt_codec_worker::run(conformance::ExamplePng::default())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("native workers are Linux-only in spike D");
    std::process::exit(2);
}
