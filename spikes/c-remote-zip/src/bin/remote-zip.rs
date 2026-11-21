//! Prints the distant-seek report: `remote-zip [--scratch DIR] [--entries A,B] [--samples N] [--edge PX] [--grace-ms MS]`.

use lt_spike_c_remote_zip::report::{Config, run};

fn main() {
    let result = Config::parse(std::env::args().skip(1)).and_then(|config| run(&config));
    match result {
        Ok(report) => print!("{report}"),
        Err(error) => {
            eprintln!("remote-zip: {error}");
            std::process::exit(1);
        }
    }
}
