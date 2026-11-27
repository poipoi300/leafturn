//! The media pack's `lt:format` worker, which opens videos as pages showing
//! their poster. The supervisor in `lt-format-host` starts it; playback runs
//! in a separate `lt-media-worker` process the host starts on demand.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    lt_codec_worker::run(lt_media_worker::ffmpeg::VideoProvider::default())
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("native workers are Linux-only for now");
    std::process::exit(2);
}
