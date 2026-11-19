//! Spike D measurements: `d-provider-boundary <results.json> [scale]`.
#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    d_provider_boundary::bench_main(std::env::args().skip(1).collect())
}
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("spike D measures on Linux");
}
