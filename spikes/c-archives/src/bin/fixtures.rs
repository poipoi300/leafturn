//! Generates the spike's fixtures: `fixtures <dir> <full|tiny> [id...]`.

fn main() -> std::process::ExitCode {
    lt_spike_c_archives::cli::fixtures_main(std::env::args().skip(1).collect())
}
