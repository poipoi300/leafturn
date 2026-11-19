//! Runs the whole measurement matrix, one child process per scenario:
//! `driver <fixtures-dir> <results.jsonl> [filter]`.

fn main() -> std::process::ExitCode {
    lt_spike_c_archives::cli::driver_main(std::env::args().skip(1).collect())
}
