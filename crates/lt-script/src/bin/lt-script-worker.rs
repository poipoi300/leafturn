//! Dedicated one-shot worker for headless Luau runs.

use std::process::ExitCode;

fn main() -> ExitCode {
    // Crash dumps can contain the reviewed source and snapshot data.
    #[cfg(unix)]
    if rustix::process::setrlimit(
        rustix::process::Resource::Core,
        rustix::process::Rlimit {
            current: Some(0),
            maximum: Some(0),
        },
    )
    .is_err()
    {
        return ExitCode::FAILURE;
    }

    match lt_script::worker::serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
