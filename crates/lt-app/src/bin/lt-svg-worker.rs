//! Confined SVG codec for the reader, launched by `lt-format-host`.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    lt_codec_worker::run(lt_image::SvgProvider::for_worker())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("SVG worker confinement is currently available on Linux");
    std::process::exit(2);
}
