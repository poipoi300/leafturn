//! Runs one scenario and prints its result as a JSON line: `bench <fixtures-dir> <scenario> [args...]`.

fn main() -> std::process::ExitCode {
    lt_spike_c_archives::cli::bench_main(std::env::args().skip(1).collect())
}
