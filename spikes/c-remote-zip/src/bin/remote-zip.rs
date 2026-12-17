//! Prints the distant-seek report:
//! `remote-zip [--scratch DIR] [--entries A,B] [--samples N] [--edge PX] [--grace-ms MS]`
//! or native mount verification:
//! `remote-zip mount --source DIR --mount DIR [--entries A,B] [--samples N] [--edge PX]`.

fn main() {
    match lt_spike_c_remote_zip::run_cli(std::env::args().skip(1)) {
        Ok(report) => print!("{report}"),
        Err(error) => {
            eprintln!("remote-zip: {error}");
            std::process::exit(1);
        }
    }
}
