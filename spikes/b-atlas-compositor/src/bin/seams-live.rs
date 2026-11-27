//! `seams-live RUN_DIR…`: compares the tiled and unsplit captures of seams
//! runs, one JSON line per capture. It exits with failure when any capture
//! shows a crack, a difference above the tolerance or too little contrast
//! across its seams, and with a usage error when no run is given or a run
//! cannot be read.

use std::process::ExitCode;

use spike_b_atlas_compositor::seams_live::{all_pass, analyze_runs};

fn main() -> ExitCode {
    let dirs: Vec<String> = std::env::args().skip(1).collect();
    let reports = match analyze_runs(&dirs) {
        Ok(reports) => reports,
        Err(error) => {
            eprintln!("seams-live: {error}");
            return ExitCode::from(2);
        }
    };
    for report in &reports {
        println!("{report}");
    }
    if all_pass(&reports) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
