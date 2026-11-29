//! Dedicated one-shot worker for headless Luau runs.

use std::process::ExitCode;

fn main() -> ExitCode {
    lt_script::worker::run()
}
